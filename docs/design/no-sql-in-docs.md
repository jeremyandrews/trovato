# No SQL in docs: the audit

B341's starting question: does any user facing doc tell a site builder or
operator to change the database by hand, where the admin UI, a `trovato` CLI
command or a config YAML file under `config import` already does it, or could?

Scope: `docs/`, `README.md`, `demo/`, plugin READMEs. Not `docs/design/`, not
`CHANGELOG.md` (both out of scope by the task). Found by grepping every other
Markdown file for `INSERT INTO`, `UPDATE ... SET`, `DELETE FROM`, `ALTER
TABLE`, `TRUNCATE`, `COPY ... FROM`, `psql`, and "set the X key in the Y
table" phrasing, then reading each hit in context.

## Rewritten in this part

| # | File : line(s) | What it told the reader | Supported path | Fix |
| - | - | - | - | - |
| 1 | `building-your-first-site.md:19-32` | `INSERT INTO site_config` to set the front page | **Configuration > Site settings** (`/admin/config/site`), already linked right above the SQL; `variable.site_front_page.yml` with `trovato config import` | Dropped the SQL, kept the UI step, added the YAML form for a scripted setup |
| 2 | `plugin-queue.md:243-257` | `SELECT`/`UPDATE plugin_queue` "SQL / CLI (operators)" to inspect and requeue a dead job | `GET /api/v1/queue/dlq` and `POST /api/v1/queue/dlq/{id}/requeue`, documented two paragraphs above the SQL it duplicated | Removed the SQL block; the JSON API is the whole surface, so said so |
| 3 | `phase-6d-features.md:308-324` | `CREATE TABLE search_field_config` under "Architecture Notes", read as "the way" to configure search fields | `/admin/structure/types/{type}/search` (already documented earlier in the **same file**, under "User Guide"); `search_field_config.<id>.yml` with `trovato config import` | Replaced the schema dump with a note naming both paths and saying plainly there is no reason, and no supported way, to touch the table directly |
| 4 | `plugin-development.md:247-250` | `INSERT INTO gather_query` seeding a stored Gather query, presented with no context | This *is* the kernel's supported plugin-install mechanism (`[migrations]` in `plugin.toml`, run once by the migration runner, tracked in `plugin_migration`); see "Gaps found, not fixed" below for why it stays SQL | Kept the example, added a sentence saying plainly this is the plugin author's install code, not something a site builder runs, and named the non-plugin alternative (the admin gather builder, or a `gather_query.<id>.yml` file with `config import`) for anyone who wants a stored gather without writing a plugin |
| 5 | `UPGRADING.md:684-686` | `psql "$DATABASE_URL" -c "UPDATE pagefind_index_status ..."` to request a search index rebuild | `trovato search rebuild` (`crates/kernel/src/main.rs`, `SearchAction::Rebuild`) does exactly this write | Swapped the `psql` line for the CLI command |
| 6 | `docs/tutorial/part-02-ritrovo-importer.md:336-340` and `recipes/recipe-part-02.md:202-207` | `psql` counts of `item` and `plugin_queue` to watch the import land | `/admin/content?type=conference` (shown two steps later in the same doc) counts conferences; `/admin/config/importer`'s "Jobs waiting in the import queue" (shown right after) counts the queue | Pointed at both existing admin screens instead |
| 7 | `part-02-ritrovo-importer.md:396-406` and `recipe-part-02.md:253-266` | `psql` `GROUP BY` of items per stage | **Structure > Stages** (`/admin/structure/stages`) already counts what references each stage, items among them (`Stage::reference_counts`) | Pointed at that screen; noted it counts every item on the site, not conferences alone, which at this point in the tutorial comes to the same numbers |
| 8 | `part-05-forms-and-input.md:108-123` and `recipe-part-05.md` Step 2.1 | `psql` reading one item's status, stage and raw field value | The status is already shown two paragraphs later on `/admin/content` (pictured); the stage was already asserted by the plugin's own "Thank you" message; the raw-string storage is already visible in how the page renders it (pictured) a few lines further down | Removed the query; stated the same facts in prose, each pointing at where it is already visible |
| 9 | `part-06-community.md:299-304` / `:356-358`, and `recipe-part-06.md` Step 9 / Step 10 | `psql` to find a conference's id by title; `psql` to count `mail_outbox` | `/admin/content` filtered by **Title contains**, then the id is in the edit URL; no admin path exists for the outbox count (see gap below) | Replaced the id lookup with the UI path; dropped the outbox query (the surrounding prose already states the expected fact, 0, without it) |
| 10 | `part-07-going-global.md:141-146` and `recipe-part-07.md` Step 4 | The same conference-id-by-title `psql`, repeated | Same as above (reuses the id the reader already found in Part 6) | Replaced with a reference back to the Part 6 UI step |
| 11 | `part-08-production-ready.md:428-437` and `recipe-part-08.md` Step 4.3 | `psql count(*) from item` on two databases, to confirm a restore | `/admin/content` with no filter reports its result count at the top of the list on each site | Replaced with the two admin screens; reordered the surrounding sign-in step so the admin page is reachable |

Every screenshot touched by the tutorial changes already exists in the
document, for the screen the rewrite now points at; none of the above needed a
new one. The Ritrovo demo site (plugins, config, seed data) that the tutorial
walks through lives in a separate repository from this kernel checkout, so no
part of it can be run or screenshotted from here regardless.

## Gaps found, not fixed (here)

These have no supported non-SQL path today. Rewriting the doc to point at a
UI or CLI that does not exist would just move the lie; each is listed so the
capability can be added, and the doc fixed alongside it.

| # | File : line(s) | Key / table | Why no UI/CLI exists | Recommended fix |
| - | - | - | - | - |
| G1 | `plugin-queue.md:124-130` | `queue_runner` in `site_config` | **Done in Part 2.** Kept out of `config import` on purpose (`RUNTIME_STATE_KEYS`): whether a deployment runs a resident runner belongs to that deployment, not to a config set copied between sites. That is no reason to keep it from the admin, so it has both | **Reports > Cron** (`/admin/reports/cron`) gained a **Resident queue runner** form (`administer site`, checked on save: a cycle from 1 to 3600 seconds), and `trovato queue-runner enable [--poll-interval-secs N] / disable / show` saves through the same `cron::save_queue_runner_config` and writes the same site log entry. Cron now hands draining over only to a runner running in its own process, so switching it on from the admin before a restart no longer leaves the queue undrained. `plugin-queue.md` lost its SQL |
| G2 | `plugin-queue.md:217-228` | `embed_policy` (`sync_types`) in `site_config` | **Done in Part 3.** It was already importable as `variable.embed_policy.yml` (not a runtime key), but had no form | **Configuration > Search settings** (`/admin/config/search`) gained an **Embedding** form, one **Embed when saved** box per content type, saved by `POST /admin/config/search/embedding` in `admin_embed.rs` through the form pipeline (`administer site`; a type the site does not have is refused) and `EmbedPolicy::save`. `plugin-queue.md` lost its SQL and names the admin path, then the YAML file |
| G3 | `docs/deployment/mail.md:86-90` | `tenant.data.mail_limits` (JSONB) | **Done in Part 4.** A network setting with no tenant admin UI to put it in: per site limits are the network operator's, not a site administrator's, so the scripted path is the whole surface | `trovato mail limits <site> [--hourly N] [--daily N] [--transactional-hourly N] [--clear]`, through `mail_worker::set_site_mail_limits` (keeps the rest of `tenant.data`), written to the site log; `mail.md` lost its SQL |
| G4 | `docs/deployment/mail.md:106-109` | `mail_suppression` | **Done in Part 4.** Network wide, same reasoning as G3, and the bounce webhook that fills it automatically is still to come (BG18) | `trovato mail suppress <address> [--detail note]` and `trovato mail unsuppress <address>`, through `mail_worker::suppress_address` / `unsuppress_address` (address checked and lower cased as the workers compare it), written to the site log; `mail.md` lost its SQL |
| G5 | `part-06-community.md:356-358` (before this part's fix) | `mail_outbox` count | No admin screen reports outbox size; the doc already says so in the surrounding prose | Same: flagged, not scheduled here; the tutorial passage was simplified to drop the query rather than invent one |
| G6 | `UPGRADING.md:32`, `docs/deployment/upgrades.md:65` (found by Part 5's guard) | An INVALID index left by a kernel migration's failed concurrent build | Recovery from a failed upgrade step, not a setting; the fix (`DROP INDEX CONCURRENTLY <name>;`, then rerun the migration) belongs to the migration runner, which this series does not change | A `trovato migrate` option that drops the INVALID index it finds and retries. Allowed in `scripts/docs-no-sql-allowlist.txt` until then |
| G7 | `UPGRADING.md`, "Renaming the type" | The machine name of an item type, and everything that names it | Nothing renames an item type. The rename has to work on 0.107.0, which is out and cannot be given a command, before the upgrade that adds the kernel's own type `translation` | A `trovato` command that renames an item type. Until then the new release brings `scripts/upgrade/rename-translation-type.sql`, which `translation_items_test` runs (and `profile_items_upgrade_test`, for a type `profile`). Where an older copy of it gave the types of two sites two names, `scripts/upgrade/copy-group-type.sql`, which `profile_items_upgrade_test` runs, copies the group type both had. The lines that name them are allowed in `scripts/docs-no-sql-allowlist.txt` |
| G8 | `UPGRADING.md`, "Translations are items" | `item_translation`, `stage_retired_copy_translation` | A translation only an old import could have stored (of a comment, in the item's own language) cannot be removed on a screen of 0.107.0, which is out. The upgrade that makes translations items stops at one | None is needed once the table is gone. The new release brings `scripts/upgrade/repair-translations.sql`, which keeps a copy of every row it touches and which `translation_move_test` runs; the line that names it is allowed in `scripts/docs-no-sql-allowlist.txt` |
| G9 | `UPGRADING.md`, "Every site has its own search weights and lenses" | `site_lens_config`, and `superseded` in `lens_config` and `search_field_config` | No page or command gives up a site's copy of a lens, so that the site follows the plugin that ships it again. And where a plugin from outside this repository is installed, nothing says for certain whether a shared lens or weight is the plugin's or the operator's, so only the operator can say it is theirs | A `trovato` command that lists the shared lenses and weights, marks one as the operator's, and removes a site's copy of a lens. For search weights the last of these exists: "Go back to the shipped weights" on the type's search page. The lines are allowed in `scripts/docs-no-sql-allowlist.txt` until then |

G1 through G3 confirm the three settings named in the task description
(`queue_runner`, the per-type sync-embed setting, search field configuration),
except search field configuration, audited as item 3 above, which already
has both a UI and a config-import path and needed no new capability, only the
doc fix. G1 and G2 are real: Part 2 of this series adds the missing surface
for each, one PR per setting, then rewrites `plugin-queue.md`'s two SQL
blocks once the replacement exists.

## Reviewed, left alone (out of scope)

| File : line(s) | What it has | Why it stays |
| - | - | - |
| `UPGRADING.md:16-58` | `ALTER TABLE`, `TRUNCATE`, `UPDATE`/`DELETE` and `CREATE`/`DROP INDEX` examples in "Expand, then contract" | Describes the kernel's own migration contract (the rollback note once at `:773-775` was rewritten in Part 5). The kernel's own migrations are out of scope for this task, and this is documentation of their shape, not an instruction for a site builder to run |
| `docs/design/upgrades-and-probes.md:101,168,186` | Same contract, cross-referenced from `UPGRADING.md` | Under `docs/design/`, out of scope by the task |
| `INSTALL.md:34-35` | `psql -c "CREATE USER ..."`, `CREATE DATABASE` | One-time OS/Postgres-admin setup before Trovato exists at all; there is no Trovato-side alternative, because Trovato has nothing to connect to yet |
| `docs/docker-development.md:106-108` | `psql $DATABASE_URL` to open a shell | A contributor's local dev environment doc (ad hoc inspection while hacking on the kernel), not a site builder or operator doc |
| `docs/tutorial/OUTLINE.md:326,428` | Mentions of `psql` and `trovato cache clear` in a feature-coverage table and a migration note | The tutorial's own internal planning document ("the plan the tutorial is written to"), read by whoever maintains the tutorial, not by a site builder following it |
| `part-08-production-ready.md:204-206` | Prose: "a row changed with `psql` bumps no counter" | Warns against hand SQL; does not instruct it. Reinforces this task's point rather than working against it |
| `docs/deployment/mail.md:123-127` | A read-only `SELECT` to watch what is queued, failing or held | Read-only, and not one of the cases named in the task; left as the operator's monitoring query, same as `docs/design/*`'s diagnostic SQL throughout the design corpus |
| `plugin-development.md:1653-1659,1673-1679,1689` | `host::execute_raw("UPDATE ...")` inside ```` ```rust ```` examples, under "Raw SQL (Requires `raw_sql`)" | Teaches a plugin *author* the host API for issuing SQL from their own compiled plugin code; not an instruction for a site builder or operator to run SQL against the live database by hand |
| `docs/design/*`, `CHANGELOG.md` | Everything else the grep found | Out of scope by the task |

Reviewing Part 5 found two more lines that read as a hand write, and Part 5
rewrote them rather than allow them: `UPGRADING.md:773-775` suggested a
`DELETE FROM file_reference` to reverse a backfill migration that needs no
reversal, and `part-10-best-practices.md:198-199` made clearing the cache after
a `psql` write a best practice heading.

## What Part 2+ of this series does with this list

1. G1 (`queue_runner`): done in Part 2, on the cron report and as
   `trovato queue-runner`; `plugin-queue.md` lost its SQL.
2. G2 (`embed_policy`): done in Part 3, on the search settings page;
   `plugin-queue.md` lost its other SQL block.
3. A guard: done in Part 5. `./scripts/pre-commit-check.sh` runs
   `scripts/docs-no-sql-check.sh`, which fails on a writing SQL statement or
   a `psql` command in user facing Markdown. The lines that stay (this
   document's "Reviewed, left alone" table) are in
   `scripts/docs-no-sql-allowlist.txt`, each with its reason.

G3 and G4 were done in Part 4 as `trovato mail` commands. G5 stays a note:
the tutorial no longer asks for the outbox count, so no doc points at SQL
for it.
