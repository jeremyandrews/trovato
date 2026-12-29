# Known issues

<!-- version:begin -->
What is outstanding in 0.108.0.
<!-- version:end -->
This is the list that would otherwise be a surprise, so it is written down
rather than discovered.

Trovato was developed privately and is published as a pre-1.0 release for
exactly the reasons on this page. Nothing here is a secret being managed; it is
a backlog being worked in the open. [ROADMAP.md](ROADMAP.md) says what happens
to each item, and [docs/BACKLOG.md](docs/BACKLOG.md) lists every finding, including
the smaller ones this page does not describe, with its verified status and whether a
Ritrovo row waits on it.

## Security

### Security findings from private development are not independently verified

Several security audits were run during private development and their findings
were addressed, but the fixes have not been re-verified by anyone other than the
person who made them, and the audits themselves were not independent. Treat the
security posture as "reviewed once, by the author" until that changes. An
independent review of those findings is welcome; the brief written for one is
[docs/security/REVIEW-BRIEF.md](docs/security/REVIEW-BRIEF.md). It does not
block 1.0.

### Inline scripts and event handlers still block under the policy

`style-src` no longer carries `'unsafe-inline'` (BL-68, closed). `script-src`
never did, but not because nothing needs it: four templates still depend on
inline `<script>` blocks (account recovery, sessions, passkeys and the admin
recovery settings) and five more on inline `on*=` handlers, and the enforcing
policy blocks every one of them. Those have to move to `static/js/`. See BL-08
in [docs/BACKLOG.md](docs/BACKLOG.md).

### Dependency advisories are fixed, not suppressed

`cargo audit` runs in CI, and `.cargo/audit.toml` is where a suppression would
be recorded, with its reasoning and a review date. Its ignore list is empty:
every advisory against a crate in `Cargo.lock` has been fixed by upgrading the
dependency.

The plugin runtime is wasmtime 51.0.2, the version `Cargo.lock` holds, and no
advisory against it or any other locked crate is carried on a justification.
`sqlx` 0.9 makes `rsa` an opt-in MySQL feature, so it is not in the lock file,
and `libsqlite3-sys` is not compiled because Trovato uses PostgreSQL only.

## Completeness

### There is no plugin registry, and no package format

A plugin is a directory containing a compiled `.wasm`, an `.info.toml` manifest
and any migrations. `trovato plugin install <name>` takes a machine name and
reads it from the plugin search path. There is no archive format, no install
from a URL, and no index to discover plugins from. Distribution today means
telling someone where the directory is.

`PLUGINS_DIR`, `TEMPLATES_DIR` and `STATIC_DIR` accept several directories, so
an application can keep its plugins, templates and assets in its own repository
rather than inside a Trovato checkout. That is the mechanism a package format
would eventually build on. Each directory still has to be named in the search
path by hand, and a plugin in any but the first one that takes the name of a
plugin shipped with Trovato loads only when `PLUGIN_OVERRIDES` lists it. A plugin's own `static/` and `templates/` subdirectories are
discovered automatically for every plugin enabled at startup.

### Languages are configuration import only, on purpose

A site's language set is part of its definition rather than something an operator
changes while running it: it is decided once, it belongs in the config set that a
deployment applies, and `language.{code}.yml` is that. So there is no admin screen
for it, and this is a decision rather than a gap.

The other half of the reasoning is that a language screen on its own would not help
much. Adding a language row is the small part of adding a language; the work is the
interface strings and the content translations. This page used to say that
`trovato_locale` handles the first at `/admin/config/locale` by importing `.po`
files. It does not, in either half. The plugin is 47 lines: it implements `tap_menu`
and `tap_perm` only, declares no host interfaces, and registers its two menu entries
with a `callback` and no `tap_page` behind it, so both paths are a startup warning and
a 404. And `LocaleService::import_translations`
(`crates/kernel/src/services/locale.rs:74`) has no caller anywhere in the tree: no
route, no CLI command, no config entity, so no `.po` file can be imported by any
means. `trovato_locale` preloads the default language and no other `load_language`
call exists (`crates/kernel/src/state.rs:645`), so a site's second language is served
entirely in the first language's strings.

That is the same shape as the content translation paragraph below, and it has the
same consequence: a form that adds a language row would look like the feature without
being it, because neither of the two things that make a language work can be done at
all. See BL-98 in [docs/BACKLOG.md](docs/BACKLOG.md).

Content translations used to be the weaker half of that sentence. The kernel read
`item_translation` everywhere a page is rendered and **nothing wrote to it**, so
outside the tests the only way to add a translation was SQL.

Two of the three write paths now exist. `/admin/content/{id}/translate/{lang}`
takes a POST that saves one, with the same `_token` protection as the rest of the
admin, and a delete route withdraws it; the form is built from the content type's
own text fields, since a boolean or a file reference is the same value in every
language. And `item_translation.<uuid>.<lang>.yml` is a config entity, placed
after `item` in the import order, so a config set ships an item and its
translations in one pass and a translated site exports and re-imports like any
other.

The third is a finding rather than a fix. There is no SDK-visible way for a
plugin to write a translation, because no WIT item write can carry a language:
`save-item` takes opaque item JSON and the host behind it builds `UpdateItem`,
which has no `language` field, and `CreateItem` with `language: None` hardcoded
— so a plugin cannot set even an item's own language, let alone a translation of
it. Adding one means changing a WIT signature. See BL-02 in
[docs/BACKLOG.md](docs/BACKLOG.md).

Interface strings are still the open half: see BL-98 above.

`crates/kernel/tests/config_admin_coverage_test.rs` holds this decision as a table:
every config entity type there either names a screen that must serve or names the
sentence above, and a new config entity type fails that test until somebody decides
which it is.

### Lens configurations are configuration import only, for now

A lens configuration has no admin screen yet: `lens.{item_type}.{lens}.yml` is how
a site sets the fields, groups and layout an item type is shown with, through
`trovato config import`, and the screen that edits it comes with B478j
([docs/design/display.md](docs/design/display.md)). Until then a type with no
configuration is drawn through its generated default, every field in the type's
field order, which is what every item page did before lenses, in that order.

### Vote kinds are configuration import only, for now

A vote kind has no admin screen yet: `vote_kind.{name}.yml` is how a site defines
what users may cast (stars, up or down, or a reaction set), which item and comment
types accept it and who sees the voters, through `trovato config import`. The
screen comes with the vote widgets (B294b). The kind's two permissions, `vote {name}`
and `view {name} results`, are on the permissions grid as soon as it is imported
([docs/votes.md](docs/votes.md)).

### What is configuration import only, in full

**Sixteen of the nineteen kernel config entity types have an admin screen** (files have
the media screen at `/admin/content/files`, plugin status `/admin/plugins`); `language`
is import-only by the decision above, and `lens` and `vote_kind` until their screens exist (above).
A plugin's config tables (`[config] tables` in its manifest) are entity types too,
managed on that plugin's own screens. That leaves the
`variable` type, which is a key/value store rather than one thing, and so is
partly covered:

| Setting | Screen |
|---|---|
| `site_name`, `site_slogan`, `site_mail`, `front_page`, `items_per_page`, registration mode, the SMTP settings, `notify_admin_on_register`, `update_check` | `/admin/config/site` |
| `pathauto_patterns` | `/admin/config/pathauto` |
| `robots_txt_custom` and the AI crawler toggles (`gptbot_blocked` and the rest of `AI_CRAWLERS`) | `/admin/config/site` |
| Settings a plugin declares under `[config.settings]` in its manifest | `/admin/plugins/{plugin}/settings` |

There is deliberately **no generic variable editor**, and there should not be one.
A form that writes arbitrary JSON into arbitrary `site_config` keys is a form that
can break a site in ways the kernel parses at startup, with no validation possible
because the schema is per key. What a specific variable needs is a specific field on
a specific screen, which is how the covered ones got there. A plugin's `[config.settings]`
declaration is what makes its own settings specific in the same sense: a label, a
type and a server-side check, one entry per setting, rather than one form for
every key a plugin might ever write.

A plugin's `plugin.{plugin}.{name}` key that is not declared under
`[config.settings]` is the plugin's own runtime state, such as a timer's last
fired time, and has no screen by design: the same reasoning against a generic
variable editor applies to it. `trovato_ai.field_rules` stays import only for
now too: it is a structured list of rules, not a scalar setting, so it does
not fit `[config.settings]` either; see BL-175 in
[docs/BACKLOG.md](docs/BACKLOG.md).

This list is no longer only prose. `crates/kernel/tests/config_admin_coverage_test.rs`
holds the audit as a table: every config entity type either names an admin path that
must serve for an administrator, and must not serve for an anonymous visitor, or
names the sentence in `KNOWN-ISSUES.md` that records it as a deliberate decision. A
new config entity type fails that test until somebody chooses.

The prose version of this list drifted before, which is why: menus were listed among
the types *with* screens for a while and did not have one.

Because import is the only path for what remains, it refuses to apply a set
containing a file it cannot parse: the run names every offending file, exits
non-zero, and writes nothing. It used to skip such a file with a warning and report
success, which meant an entity that never arrived with nothing that said why.

### A plugin enabled while the server runs registers its permissions on restart

`tap_perm` is dispatched at boot and its result stored, so every plugin enabled
at startup has its permissions in the grid and nameable in a `role.*.yml` file.
Enabling a plugin from `/admin/plugins` changes only its stored status: the
runtime loads the plugins that were enabled at boot and builds the tap registry
from that set once, so a plugin enabled afterwards has nothing to dispatch to,
and its permissions appear on the next start of every server. This is the same
restart boundary `plugin enable` on the CLI documents and the one `tap_install`
already waits for.

### Semantic search has no approximate index

Vector similarity is computed exactly, comparing against every candidate row.
This is correct and it is fine at small scale; it does not stay fine as the
corpus grows. There is no ivfflat or hnsw index on the embeddings table yet.

### Migrations only move forward

There is no down migration and no rollback. Recovering from a bad migration
means restoring the database. Plan accordingly before upgrading a production
site.

### Templates are read once, at startup

There is no filesystem watch. `ThemeEngine::reload` exists and nothing calls it, so
a template change needs a restart in development and production alike.

### A revision's authorship can change, and nothing else about it can

`item_revision` rows are immutable by database trigger: a revision is a snapshot,
and a snapshot that can be edited is not a history. That invariant is narrowed
by one case. When an account is deleted, its revisions' `author_id` is set to the
anonymous author; every other column must be byte-identical or the trigger still
refuses.

The narrowing is needed because `item_revision.author_id` is
`NOT NULL REFERENCES users(id)` with no `ON DELETE` action: without it the
trigger and the foreign key together would make an account that had ever saved
an item undeletable. The alternatives are deleting other people's content
history or refusing erasure to anyone who ever wrote anything.

The enforcement compares whole rows (`to_jsonb(NEW) - 'author_id'` against the same
of `OLD`) rather than listing columns, so a column added to that table in future is
covered rather than silently exempted. See
`crates/kernel/migrations/20260819000001_allow_revision_author_anonymization.sql`,
which carries the reasoning.

### The two theme taps are declared and not dispatched

`tap_theme` and `tap_preprocess_item` are in the WIT and nothing dispatches them.
Each needs a decision first, and neither is what a plugin-served page uses to reach
the theme — that is the `theme` field on the `tap_page` response, added at 0.101 and
used by `plugins/trovato_contact`.

`tap_theme` is `() -> string` and nothing consumes what it would return. A tap that
registered templates would need a rule for where its answer sits among the
template roots the kernel already assembles from enabled plugins, and nothing
defines one.

`tap_preprocess_item` would let a plugin alter an item's render context, and the
open question is which keys it may overwrite. `csrf_token`, `user_is_admin` and
`content` are in that context, so "anything" is wrong; `breadcrumbs` is exactly
what a plugin would legitimately want to change, so a blanket deny-list is wrong
too. `crates/kernel/tests/plugin_surfaces_test.rs` pins the current state, so this
entry cannot drift out of date without a test failing.

### A plugin's mail reaches only the site's contact address and its own members

`send-to-site-contacts` refuses to send anywhere except the site's own contact
address. A plugin that declares `mail_users = true` may also call `send-to-user`
for one eligible member of the site, never for an arbitrary address; that path
is bounded by the `mail_users` bucket per plugin and the `mail_recipient`
bucket per plugin and member, and refuses a member who opted out. Neither
reaches strangers.

How *often* a plugin may send to the contact address is bounded on every path, request, `tap_cron`,
`tap_queue_worker` and `tap_install` alike, by the `mail` rate-limit bucket,
checked inside the host function and keyed by plugin: 100 messages an hour by
default, configurable like every other bucket (`TROVATO_RATE_LIMIT_MAIL`, or the
`rate_limit.mail` site config key). Keyed by plugin rather than by client
because the mailbox being protected is the site's own, which a plugin in a loop
floods regardless of who set it going. The limit is tested in
`crates/kernel/tests/plugin_mail_rate_limit_test.rs`.

### The display layer is only partly built

Gathers are drawn through spreads (`list`, `grid`, `table`, B478e), items
through lenses and their values through looks
([docs/design/display.md](docs/design/display.md)). The interactive spreads
(carousel, gallery, accordion, tabs and the rest), plugin spreads and the no
code admin with a live preview are later runs. Image sets and the image style
fixes shipped in B478h; what is left of them:

- A crop keeps the centre of the picture: a focal point per file is not built.
- WebP derivatives are lossless (the encoder has no lossy WebP), so the seeded
  sets offer AVIF and the original's format, not WebP.
- The `sizes` of an image outside a spread, and of a theme's `post_list`
  listing, is `100vw`: the kernel knows a spread's cells, not a theme's
  content width.
- Unversioned derivative directories (`styles/<style>/`) the previous release
  wrote are not swept; a later release removes them.

## Contract and versioning

### The frozen plugin contract is enforced by policy, not by tooling

The plugin boundary is frozen and does not change before 1.0. The `SDK Semver
Gate` CI job runs `cargo-semver-checks` against it, but under SemVer's 0.x rules
a breaking change is permitted by a minor bump, so the gate cannot fail one.
Until 1.0.0 the freeze is held by review. See
[docs/design/Versioning.md](docs/design/Versioning.md).

### An old pre-freeze manifest passes the version check

The compatibility rule is `major ==` and `minor <=`, so a manifest declaring an
early `api_version` such as `"0.2"` is accepted by any kernel whose major is
also `0`. Nothing was ever released against the pre-freeze API, so no such plugin exists
outside this repository's own history, but the check is a compatibility gate and
not a provenance check, and it is worth knowing which of the two it is.

## Testing

### The local test gate is stronger than CI

CI splits the integration tests across six shards with six separate
databases. A local `cargo test --all` runs every target against one database, so
it catches cross-file interference through shared fixtures that CI can miss. The
local run is the stronger gate; see CONTRIBUTING.md.

Two things run the other way, and CI is the stronger gate for them: each shard
runs its targets **twice** against one database and fails if a pass grew the
shared fixture, and the database it starts from is never migrated, so the harness
has to prepare it. A single local `cargo test --all` demonstrates neither.

### What the suite needs, and what it waits for

Re-inventoried 2026-10-05, when `cargo test --all` was made runnable twice:

**No test reaches the network.** Postgres and Redis are required, and the S3
storage tests use an S3 store at `TROVATO_TEST_S3_ENDPOINT` when set (CI starts
a throwaway MinIO) and an in-process fake otherwise. Everything else is served
in-process: `update_status_test` and
`ai_cost_pricing_test` bind an axum app to `127.0.0.1:0` and point the kernel at
it, which is why `RuntimeConfig::update_check_endpoint` is configurable at all.
No `#[ignore]`d test needs the network either: the `#[ignore]`s in the tree
are benchmarks and timings run by hand, a screenshot seeder, and the
`plugin_access_input_test` tests held pending a ruling.

**Some tests sleep, each bounded.** `url_alias_test` waits 10ms so that two
aliases get different UUIDv7 milliseconds, which is a real ordering dependency on
the clock rather than a guess about speed. `cron_disconnect_test` polls a Redis
key every 100ms for at most 100 tries, which is a poll with a ceiling rather than
a fixed wait. Those two are not timing assumptions that a loaded machine can break.
`image_metadata_test` waits 1.1s so that a second store lands in a later second
than the first, and `timer_test` waits 4s to show that a timer that must not
start has not.

**Some assertions do measure elapsed time.** `zero_downtime_test` bounds its
drain and shutdown waits with ceilings of 2 to 15 seconds and floors of 2 and 4
seconds. Three more are in `plugin_queue_v2_test`: that
a CPU-burning job really ran to its 5-second budget (floor 3.5s), that a drain
pass stops at its own budget (ceiling 12.5s), and that the drain abandons a job
that will not return (ceiling 5s). Measured on an 18-core machine at load
average 3.7 and again at 44.8, they came in at 4.97/4.85s, 4.96/4.93s and
2.02/2.29s — the same values at both loads, so they are measuring the code. If
they ever do start failing on a loaded machine, the margins to widen are the two
ceilings, not the floor: load delays a job, which pushes the first measurement
away from its bound and the other two toward theirs.
