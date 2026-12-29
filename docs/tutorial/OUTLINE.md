# The Ritrovo tutorial: outline

This is the plan the tutorial is written to. It says what each part is for, what
the reader builds in it, which features it teaches, and what works at the end.
[FEATURE-MAP.md](FEATURE-MAP.md) is the other half: every kernel feature, and
the part and step that teaches it or the reason nothing does.

## Who owns what

Four documents outside the tutorial cover some of the same ground. Each topic
has one home. The other documents link to it and do not repeat it.

| Topic | Home | The others |
| :- | :- | :- |
| Running the kernel, the installer, a first content type, gather, alias and pathauto pattern | Tutorial Part 1 | `building-your-first-site.md` links to Part 1 for the install and no longer repeats it |
| A site with no code: pages, the bundled blog, the front page, menus | `building-your-first-site.md` | The tutorial links to it from Part 1 and Part 3 for pages and the blog |
| Template names, suggestions and the search path | Tutorial Part 3 | `building-your-first-site.md` keeps one paragraph and links to Part 3 |
| Writing a plugin from nothing: the SDK, taps, host calls, migrations, tests | `plugin-development.md` | The tutorial reads Ritrovo's real plugins and links here for writing your own |
| Tap and host-call signatures, field types, builders, a cheat sheet | `plugin-quick-reference.md` | `plugin-development.md` and the tutorial link to it |
| The `[capabilities]` table, `raw_sql`, `db_tables`, host interfaces | `plugin-capabilities.md` | Tutorial Part 2 links to it when the reader opens the importer's manifest |
| What Ritrovo's own plugins do, and why | The Ritrovo repository (`docs/`, each plugin's source) | The tutorial quotes the files at the named commit and links to them |
| Best practices, each backed by the code path it relies on | Tutorial Part 10 | Each part ends with a short "Do it this way" box that links to Part 10 |

The tutorial does not teach the SDK line by line. A reader who wants to write
a plugin finishes Part 2 knowing what a plugin is and where its source lives,
then reads `plugin-development.md`.

## The pin

The tutorial runs one kernel and one Ritrovo, and names both at the top of
every part:

| | |
| :- | :- |
| Ritrovo | `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1` |
| Kernel image | `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` |
| Kernel source | `jeremyandrews/trovato` at `cad74d6509e115d9cd0005566843549be1c3a03a` (0.106.0) |

The reader runs the published image, never a kernel build. Ritrovo's plugins are
built by the reader from source and reach the kernel through `PLUGINS_DIR`.
Nothing the reader runs depends on a compiled file committed anywhere.

The image is newer than the one Ritrovo `f48b9a1` names in `kernel-release.toml`
(`nightly-3a3572d`). Running every step in a browser against that image found
forms that could not be used: an item under a workflow could not be saved without
moving it, the speaker field never searched, the translate screen blanked the
fields a translator left empty, Preview on a form with a Blocks field saved the
item, the passkeys and sessions pages did nothing, and a file upload spent the
form's token so the save after it failed. #371 fixed the first four on `main`,
and the last two were already fixed there. #372, whose merge is `cad74d6`, then
fixed two more: the first click on Save on a Blocks form, and the Moderated
list's Edit link. Ritrovo's plugins are built for kernel API 0.106, which `cad74d6`
serves, and they load on it unchanged. The image also carries #373, which lets
a site import Ritrovo's `it.po` (Part 7). The tutorial names `nightly-cad74d6`
until Ritrovo moves its pin past it, and then moves with Ritrovo.

Every feature on kernel `main` at `cad74d6` is in the image.

## The arc

A reader starts with an empty machine and Docker. By Part 9 they have Ritrovo
as a production shaped site: thousands of real conferences, an editorial
workflow, forms, accounts and comments, two languages, search, AI with budgets,
and the settings a public site needs. Part 10 collects what they learned into
rules.

Each part opens with the goal, says what the reader will have and why they want
it, and closes with it working and a screenshot that proves it. Each part needs
only what came before it.

| Part | File | The reader's goal |
| :- | :- | :- |
| 1 | `part-01-hello-trovato.md` | "I have a site of my own with a page that lists conferences." |
| 2 | `part-02-ritrovo-importer.md` | "Thousands of real conferences arrive by themselves and stay current." |
| 3 | `part-03-look-and-feel.md` | "It looks like a conference site, and people can find a conference near them." |
| 4 | `part-04-editorial-engine.md` | "Nothing goes public until a person checks it, and an editor can fix a typo without the typo going live." |
| 5 | `part-05-forms-and-input.md` | "Organisers can send in their own conference, it waits for review, and speakers can see which calls for papers close soon." |
| 6 | `part-06-community.md` | "Attendees can sign up, follow a conference and talk about it." |
| 7 | `part-07-going-global.md` | "An Italian visitor reads the site in Italian." |
| 8 | `part-08-production-ready.md` | "The site survives real traffic, a bad deploy and a lost disk." |
| 9 | `part-09-ai-and-search.md` | "People find a conference by what it is about, and editors get help writing, without a surprise bill." |
| 10 | `part-10-best-practices.md` (new) | "I know how to build the next site the right way." |

Order: Part 8 comes before Part 9 because AI is the feature with a running
cost, and budgets, rate limits and observability are in place first. Search
appears in Part 2 (the importer feeds the index) and is explained in Part 9.

No part file is renamed, so nothing that links to one breaks. The images folder
`images/part-ai/` becomes `images/part-09/`; nothing outside the tutorial links
to it. `part-10-best-practices.md` is new.

## The parts

Each part lists its steps, what the reader builds, the features it teaches (as
named in FEATURE-MAP.md), what works at the end, and the screenshots it needs.

### Part 1: Hello, Trovato

Goal: a site of your own, with a page that lists conferences you typed in.

1. **Run the kernel.** Docker network, Postgres 16 with pgvector, Redis 7, the
   kernel image. `/health`. The installer (welcome, administrator, site,
   complete). Sign in.
2. **A content type.** `conference`, built by hand at `/admin/structure/types/add`
   with Ritrovo's machine names and kinds: Website URL, Start Date (required,
   filterable and sortable), End Date (required), City, Country, Online, CFP URL,
   CFP End Date, Summary. Why the names match Ritrovo's: Part 2 imports the full
   type over this one and your conferences keep their values.
3. **Three conferences** at `/admin/content/add/conference`: the item page,
   `/item/{id}`, the JSON at `/api/v1/item/{id}`.
4. **A gather** at `/admin/gather/create`: filters on type, status and start
   date, a sort, the list format, a canonical URL. The alias `/conferences`.
5. **Pathauto**: `conferences/[title]`, save, regenerate, and the three new URLs.

Ends with: `/conferences` lists three conferences, soonest first, each at a
readable URL.
Screens: installer welcome; field list; add form; gather form;
`/conferences`; pathauto screen; `/conferences` with readable links.

### Part 2: Ritrovo arrives

Goal: thousands of real conferences, imported and kept current with no typing.

1. **Get Ritrovo.** Clone at the pinned commit, `cargo build --target
   wasm32-wasip1 --release`, `scripts/assemble-overlay.sh`. What is in
   `overlay/plugins/`: a module and a manifest per plugin.
2. **Read a plugin.** `ritrovo_importer.info.toml`: taps, capabilities, the
   `raw_sql` grant, migrations, `default_enabled`. Link to
   `plugin-capabilities.md`.
3. **Point the kernel at it.** Re-create the kernel container with
   `PLUGINS_DIR` with `PLUGIN_OVERRIDES=ritrovo_importer`, `TEMPLATES_DIR` and
   `STATIC_DIR` (later entries win),
   `UPLOADS_DIR` and `CRON_INTERVAL_SECS`. `trovato plugin list`: six Ritrovo
   plugins, discovered and disabled.
4. **Configuration as files.** `demo/config/`: one YAML file per entity. Import
   with `--dry-run` first. The first try fails on `manage own subscriptions`,
   and the error says why: a role names a permission a plugin declares, and the
   kernel learns a plugin's permissions when it boots with the plugin enabled.
   Enable `ritrovo_notify`, restart, import again: it succeeds and replaces the
   Part 1 type and alias with Ritrovo's.
5. **Turn it on.** Enable the other five, plus the kernel's `trovato_search`
   and `trovato_ai`; import the seeds; restart. The configuration comes first
   because `tap_install` fires on the first boot after enable, and the importer
   looks up the topics then.
6. **Watch it land.** The built-in cron, the queue, `/admin/reports/cron`, the
   importer's two screens, the topics category. Measured: drained in under two
   minutes.
7. **Where it all went.** Thousands on Incoming, a few dozen on Live. The public
   `/conferences` shows only Live. Part 4 is about moving them.

Ends with: 5,600+ conferences in the database, the public listing showing the
Live ones, filterable by topic and country.
Screens: cron report; plugin list with the raw SQL marker; importer state;
`/admin/content` full of conferences; `/conferences` with the filter form.

### Part 3: Look and feel, and finding a conference

Goal: it looks like a conference site, and a visitor can find conferences near
them or on a topic.

1. **Which file draws what.** The template search path, the suggestion chain
   (`item--conference.html`, `query--ritrovo.upcoming_conferences.html`,
   `page--front.html`), the variables a template gets.
2. **The conference page.** `item--conference.html` from Ritrovo, field by
   field. `referenced_files` for the logo and photos.
3. **Speakers.** The `speaker` type, a record reference from conference to
   speaker, and `reverse_references` on the speaker page.
4. **Finding a conference.** Exposed filters (topic, country, online,
   language), the by-city and by-country gathers and their URL arguments, the
   topic pages, `has_tag_or_descendants`.
5. **Regions, tiles and menus.** `/admin/structure/tiles`, visibility by path,
   role and audience (signed in, anonymous), the main and footer menus.
6. **Files and images.** Upload a logo; image styles; the file list.
7. **The front page.** `site_front_page` naming an item.

Ends with: the front page, a conference page with a speaker, a city listing.
Screens: front page; conference page; speaker page; listing filtered by
country; topic page; city listing; tiles admin; a speakers tile of your own;
main menu; file page; front page setting; the finished front page.

### Part 4: The editorial engine

Goal: nothing goes public until a person checks it, and an editor can fix a typo
without the typo going live.

1. **People and roles.** Create `editor_alice`, `publisher_bob`, `viewer_carol`
   at `/admin/people/add`; roles from the config set; `trovato user role-add`;
   the permission grid; "Who can do this?".
2. **Stages.** Incoming, Curated, Legal Review, Live; internal against public
   visibility; why an Incoming conference is a 404 to a visitor.
3. **The workflow.** `variable.workflow.editorial.yml`; Ritrovo's editorial
   screen; promote as Alice, publish as Bob.
4. **Fix a typo safely.** A revision; the revision list, compare and revert.
   Then content moderation on the conference type: Alice's save over a
   published conference is a draft, visitors keep the published version, and
   Bob publishes the draft. Stages are moved before moderation is on, because
   under moderation an editor's move of a published item is saved as a draft
   and does not move it.
5. **Keep editors from colliding.** Content locking; scheduled publishing.
6. **Who did what.** The audit log.

Ends with: a conference moved from Incoming to Live by two different people, a
typo fixed and reverted, the history showing both, and conferences moderated so
an editor's fix waits for a publisher.
Screens: add-user form; people list; roles; permission grid; "Who can do
this?"; stages; Alice's content list with its one bulk action; Bob's edit form
with Move to stage; Ritrovo's editorial queue as Bob; revision history;
revision compare; the latest version (a draft ahead of the published one);
moderated content; Bob's edit form while Alice holds the lock; audit log.

### Part 5: Forms and user input

Goal: organisers send in their own conference, it waits for review, and
speakers can see which calls for papers close soon.

1. **The submission form.** `ritrovo_forms` at `/conferences/submit`; what a
   plugin form is; CSRF and the form build id.
2. **Where it lands.** A submission on Incoming, and through Part 4's queue.
3. **Rich text.** Enable `trovato_block_editor`; the Blocks description; text
   formats and what the sanitizer keeps.
4. **Calls for papers.** `/cfps`; `ritrovo_cfp`'s countdown badge
   (`tap_item_view`) and its date check (`tap_item_presave`, which can report
   but not refuse); where a rule that must refuse belongs (the submission
   form). CAPTCHA on a public form, and why Ritrovo leaves it off.
5. **Kernel form features.** Preview, required fields, the item form's
   publishing options.

Ends with: a conference submitted by a signed-in organiser, reviewed and
published, with its CFP badge counting down.
Screens: the submission form's three steps, its server errors and thank-you
page; the content list and the submission as Alice; block editor; text
formats; `/cfps`; a conference page with a CFP badge; the kernel's add form.

### Part 6: Community

Goal: attendees can sign up, follow a conference and talk about it.

1. **Accounts.** Registration modes at `/admin/config/site`; register;
   approval; passkeys; sessions page.
2. **Comments.** Per-type settings; post, reply, edit; moderation queue.
3. **Following a conference.** `ritrovo_notify`: subscribe, My Subscriptions
   tile; what mail it can and cannot send.
4. **Mail.** The SMTP settings in the environment and the outbox.

Ends with: a new account that follows a conference and has commented on it.
Screens: registration mode; registration pending; users list with the new
account blocked; the account made Active; bio page; passkeys; sessions; the
conference type's comment settings; comments thread; comment moderation;
subscriptions; the read-only Email delivery panel.

### Part 7: Going global

Goal: an Italian visitor reads the site in Italian.

1. **Languages.** `/admin/config/languages`, the `/it/` prefix, negotiation.
2. **Translated content.** The Italian seed; `item_translation`; the translate
   screen; `ritrovo_translate`.
3. **Translated paths.** Italian aliases stored without the prefix, and why.
4. **Interface strings.** `trovato locale import` and `it.po`; what is and is
   not translated.

Ends with: `/it/conferenze` and an Italian conference page.
Screens: languages; Italian front page; Italian conference page; translations
queue; translate screen; Italian listing.

### Part 8: Production ready

Goal: the site is ready to run in public: secrets out of the repository, a
backup restored, monitoring behind tokens.

1. **Settings that change for production.** `COOKIE_SECURE`, `SITE_URL`,
   `TRUSTED_PROXIES`, `CRON_KEY`, `JWT_SECRET`, `METRICS_TOKEN`,
   `HEALTH_TOKEN`, rate limits.
2. **Caching.** The two tiers, tags, `CACHE_TTL_*`, `trovato cache clear`.
3. **Watching it.** `/health`, `/metrics`, the site log, the status report.
4. **Backups and restore.** `pg_dump`, the uploads volume, a second kernel on
   the restored copy; maintenance mode, tried on that copy; `config export`
   into its own git repository.
5. **Upgrades.** Pinning an image, `trovato migrate --status`,
   `MIGRATE_ON_START`.
6. **Deploying.** One container behind a TLS proxy; more than one server; when
   an address changes, a redirect at `/admin/config/redirects`, since changing
   an alias leaves none.

Ends with: a config export in version control, a backup restored into a fresh
database, the metrics endpoint answering only with its token.
Screens: Performance page after Clear all caches; site log; status report;
cron report; maintenance mode on, and a visitor's view of it; the add redirect
form. (Metrics are shown as command output, not a screenshot.)

### Part 9: Search and AI

Goal: people find a conference by what it is about, and editors get help
writing, without a surprise bill.

1. **Search.** `/search`, the `search content` permission, field weights,
   Pagefind and the server index, `trovato search rebuild`.
2. **AI providers.** Keys in the environment, never in config; the providers
   screen.
3. **Budgets.** Per role and per user; what a visitor sees at the limit.
4. **AI in the site.** AI Assist on the edit form, the Ask Ritrovo chat tile,
   similar conferences over pgvector, the conference assistant.
5. **MCP.** Ritrovo's `docker-compose.mcp.yml`, what the server exposes.
6. **With no key.** With the providers off, each feature says AI is not
   available and sends nothing; the demo runs without a key.

Ends with: search results for "rust", and the AI screens configured with
budgets (with or without a key).
Screens: search results; field weights; search report; providers; site log
filtered to AI provider failures; budgets; AI Assist popover; chat tile;
conference assistant.

### Part 10: Best practices

Goal: the rules, each with the code path that makes it true.

One section per area, each rule followed by the file the facts lane checks:

| Area | Rule | Code path at the pin |
| :- | :- | :- |
| Config as code | Keep every structural change in a config set under version control; import with `--dry-run` first; import is all or nothing | `crates/kernel/src/main.rs` (`Config` subcommand), `crates/kernel/src/config_storage/yaml.rs` |
| Config or plugin | Model types, gathers, roles, stages, tiles in config; write a plugin only for behaviour (taps, routes, queues) | `crates/kernel/src/config_storage/yaml.rs`, `crates/kernel/src/plugin/info_parser.rs` |
| Content types | Name fields once and never rename; mark only the fields you filter or sort on as indexed | `crates/kernel/src/gather/field_index.rs` |
| Roles | Least privilege; the administrator flag is not a role; grant plugin permissions after the plugin has booted | `crates/kernel/src/models/role.rs`, `crates/kernel/src/content/item_service.rs` (`check_access`) |
| Stages | One public stage; land imports on an internal stage; move items by workflow transitions; moderate a type the public reads, and leave moves of published items to the publisher | `crates/kernel/migrations/20260225000002_create_stage_config.sql` (`uq_stage_visibility_public`), `crates/kernel/src/models/workflow.rs`, `crates/kernel/src/content/item_service.rs` (`update_moderated`) |
| Tiles, gathers, templates | A gather for every list, a template per suggestion, never markup in config | `crates/kernel/src/theme/engine.rs` |
| Caching | A plugin's write to `item` clears the item caches, so keep the default `CACHE_TTL_ITEMS`; make every change through Trovato, and `trovato cache clear` after anything else changed the database; a plugin has no cache call | `crates/kernel/src/host/db.rs` (`clear_and_bump_tables`), `crates/kernel/src/cache/generation.rs` (`CacheKind::for_table`), `docs/plugin-development.md` (Caching) |
| Search | Weight the fields people search; gate with `search content` | `crates/kernel/src/routes/search.rs` (`SEARCH_PERMISSION`) |
| Translation | Store aliases without the language prefix; keep the item in the default language and the rest as translations; draw interface text through `t`; expect search to read no translations | `crates/kernel/src/middleware/language.rs` (`negotiate_language`), `crates/kernel/src/routes/item.rs` (`view_item`), `crates/kernel/src/i18n.rs` |
| AI | Keys only in the environment; a provider disabled until its key is set, and no empty `KEY=`; a budget on every role that can call AI | `crates/kernel/src/host/ai.rs`, `crates/kernel/src/services/ai_provider.rs` (`resolve_provider`, `resolve_api_key`), `crates/kernel/src/routes/api_chat.rs` |
| Plugins | Declare the fewest capabilities (`mail_users` only to mail members); refuse in `tap_form_validate`, not presave; write a field in its own shape; avoid `raw_sql` | `crates/kernel/src/plugin/db_policy.rs` (`PROTECTED_TABLES`), `crates/kernel/src/form/service.rs`, `crates/kernel/src/content/form.rs` |
| Security | `SITE_URL` equal to the address people use; `COOKIE_SECURE=always` behind TLS; `TRUSTED_PROXIES` set to the proxy; the CSP left on | `crates/kernel/src/session.rs`, `crates/kernel/src/client_addr.rs`, `crates/kernel/src/middleware/security_headers.rs` |
| Performance | Indexed fields for filters and sorts; the access scan cap | `crates/kernel/src/gather/access.rs` (`GATHER_ACCESS_MAX_SCAN`) |
| Operations | Built-in cron with a sane interval; migrate under the lock; tokens on health and metrics | `crates/kernel/src/main.rs` (`cron_interval_secs`, `MIGRATE_ON_START`), `crates/kernel/src/routes/health.rs` |

Parts 1 to 9 each end with a "Do it this way" box of two or three lines that
links to the matching Part 10 sections. Part 10 is where the reasoning lives.

## The words

One word, one sense, throughout:

- **item**, not "content" or "node", for one piece of content; **content type**
  for its type (the admin's own label).
- **tile**, never "block", for a box placed in a region. "Block" means only a
  block in the block editor.
- **gather**, for a stored query and the listing it draws.
- **stage**, for Incoming, Curated, Legal Review and Live.
- **the kernel**, for Trovato itself; **Ritrovo**, for the app.

## Findings recorded while planning

These came out of the inventory and the first bring-up. Each goes into the
report of the pull request that lands the rewrite; none is worked around in the
tutorial.

- Ritrovo's `scripts/check-tutorial-templates.sh` fetches the kernel tarball and
  stops with an error when `docs/tutorial/config` is missing. Once this pull
  request merges, a Ritrovo pin past it fails that script until Ritrovo drops
  the config comparison (the `'*/docs/tutorial/config/*'` member, and the
  `upstream_config` check that follows).
- Ritrovo ignores `Cargo.lock` (`.gitignore`), so two builds of one commit can
  resolve different crate versions.
- Ritrovo's `item_type.conference.yml` says the kernel has no category reference
  field kind; the pinned kernel has one (B72), and `field_topics` could be
  declared with it.
- Ritrovo's `variable.allow_user_registration.yml` uses the boolean the kernel
  replaced with `user_registration` modes.
- Ritrovo's `demo-cron.sh` and README say the kernel has no scheduler; the
  pinned kernel runs cron itself (`CRON_INTERVAL_SECS`, B178c).
- The kernel logs `tap_install not implemented or failed` as a warning for
  every plugin that has no `tap_install`, which reads like an error on a clean
  install.
- On a fresh install the stock main menu shows a "Post" link to `/blog/:slug`,
  a route pattern rather than a page.
- The gather form's Query ID field carries `pattern="[a-z0-9_.:-]+"`, which
  browsers reject as an invalid regular expression under the `v` flag, so the
  field is not checked in the browser.
- A gather saved in the table format with no fields chosen renders every column
  of the item table, `search_vector` and `tenant_id` included, and the gather
  preview shows `[object Object]` for JSON columns.

## The bring-up this plan was checked against

Run on 2026-11-29 on an Apple silicon Mac (Docker 29.8, images already pulled),
from empty volumes, against `nightly-3a3572d` and Ritrovo `f48b9a1`. These are
the commands the rewritten parts give the reader, in order; the slow steps are
timed.

| Step | Command | Time |
| :- | :- | :- |
| Ritrovo's one-command demo, for comparison | `scripts/serve-demo.sh` | 2m59s to "all checks passed": 5,686 conferences, 273 queue jobs |
| Network and services | `docker network create`; `docker run` Postgres (`pgvector/pgvector:pg16`) and Redis (`redis:7-alpine`) | seconds |
| Kernel | `docker run ... ghcr.io/jeremyandrews/trovato:nightly-3a3572d` | healthy in 6s (migrations included) |
| Installer, sign in, content type, nine fields, three conferences, gather, alias, pathauto | in the browser | by hand |
| Clone Ritrovo | `git clone`, `git checkout f48b9a1` | seconds |
| Build the plugins | `cargo build --target wasm32-wasip1 --release` | 22s with an empty cargo home; 10s warm |
| Stage them | `scripts/assemble-overlay.sh` | under a second |
| Kernel with the overlay | `docker rm -f`, `docker run` with `PLUGINS_DIR`, `TEMPLATES_DIR`, `STATIC_DIR`, `UPLOADS_DIR`, `CRON_INTERVAL_SECS=30` | seconds |
| First import attempt | `trovato config import /ritrovo/demo/config --dry-run` | fails: `unknown permission 'manage own subscriptions'` |
| Fix | `trovato plugin enable ritrovo_notify`, restart, import with and without `--dry-run` | 2s |
| Enable and seed | `trovato plugin enable` (five Ritrovo plugins, `trovato_search`, `trovato_ai`), `config import` of `seed-content` and `seed-italian`, restart | seconds |
| Import | built-in cron every 30s, 100 queue jobs a run | drained 1m40s after the restart: 5,689 conferences, 5,671 on Incoming, 18 on Live; a minute later `ritrovo_access` had promoted 20 to Live and 6 to Curated |

What this showed that the plan relies on:

- Importing Ritrovo's set replaced the Part 1 `conference` type and the
  `/conferences` alias; the three conferences typed in Part 1 kept their values,
  because the hand-built fields use Ritrovo's machine names.
- The installer does not sign you in: after "Installation complete", admin pages
  answer 403 until you sign in at `/user/login`.
- The add-field screen offers Text (plain), Text (long), Integer, Float,
  Boolean, Date, Email, Reference and Category reference. File and Blocks fields
  come only from config, which is why Part 1 has no Description field.
- The gather form offers Greater than but not "greater or equal"; Ritrovo's
  gathers use `greater_or_equal` from config.

## Where the old text was wrong

The nine parts as they stood on 2026-11-28 were audited line by line against the
pinned kernel and Ritrovo before this plan was written. What every part had in
common:

- Every command ran `cargo run --release --bin trovato` in a kernel checkout;
  the reader runs the image.
- Every `config import` read `docs/tutorial/config/`, a copy of Ritrovo's set
  that had drifted from it (5 role files against 3, 9 gathers against 6, 9 tiles
  against 5, 10 menu links against 6, a different conference field list).
- Every `psql` command named a database called `trovato` on `localhost:5432`;
  Ritrovo's is `ritrovo` and the demo publishes no Postgres port.
- Every form POST made with `curl` lacked `_form_build_id`, which the form
  pipeline has required since B83b, so each was refused as expired.
- A signed-out browser asking for a protected page gets 403 "Access denied"
  with a sign-in form, not a redirect (a JSON caller gets 401).
- Every screenshot predated the B199 admin redesign.

Counts of wrong statements found per part (a statement wrong in two ways counts
once): Part 1, 65; Part 2, 64; Part 3, 78; Part 4, 59; Part 5, 46; Part 6, 39; Part 7, 46; Part 8, 27; Part 9, 30;
the nine recipes, 214 between them. The largest single errors:
Part 2 says imports land on Live and appear at once (they land on Incoming);
Part 3's templates link images at `/file/{id}/download`, which no route answers (files are served at `/files/{path}`); Part 4 creates users by `curl` registration and activates them in SQL (the
registration rate limit and the form pipeline both refuse it); Part 4 also
documents a `SESSION_TTL` setting that does not exist; Part 6 describes an AJAX
subscribe toggle that does not exist; Part 7 imports Italian aliases with the
`/it` prefix, which no request can match; Part 8 documents S3 storage (absent
at 3a3572d; cad74d6 has it again as `FILE_STORAGE=s3`, which the new Part 8
uses) and four batch operations that nothing runs. Of the 101 images, 60 were referenced by no part.
