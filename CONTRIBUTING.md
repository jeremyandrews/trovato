# Contributing to Trovato

<!-- version:begin -->
Trovato is at 0.108.0 and the work between here and 1.0 is happening in public.
<!-- version:end -->
[ROADMAP.md](ROADMAP.md) says what that work is, and the admin screens listed
there are the most approachable place to start.

## Before you write much

Open an issue first for anything beyond a bug fix. That is not process for its
own sake: the kernel has a deliberate boundary (see "Kernel minimality" below)
and it is better to find out that something belongs in a plugin before it is
written rather than after.

## AI-assisted contributions

Trovato is written with substantial AI assistance. Contributions made the same
way are welcome, on the same terms the rest of this file describes. There is no
disclosure requirement and no separate review track.

What is asked of you is the same thing that is asked of any contributor, which
AI assistance makes easier to get wrong:

- **Understand the change you are submitting.** You should be able to explain
  why it works, what it touches, and what happens when it fails. If you cannot,
  it is not ready, however green the tests are.
- **Verify it yourself before submitting.** Run the checks below on your own
  machine. A patch that has only been reasoned about is not a patch that has
  been tested.
- **Check the claims in the description against the code.** Descriptions that
  confidently assert things the diff does not do are the characteristic failure
  here, and they cost a reviewer more time than the change saves.
- **Keep it scoped.** Unrequested refactoring of surrounding code, speculative
  abstraction and drive-by reformatting all make a change harder to review.

Please do not name the tool you used in commit messages, code comments, the
changelog or the pull request. This is a house style about noise, not a position
on AI: attribution trailers and tool mentions accumulate in the history and tell
a future reader nothing they need. The same rule applies to `Co-Authored-By`
trailers of any kind.

Four things hold the rule for tool attribution, so it does not rest on memory.
Turn on the repository's git hooks once per clone:

```sh
git config core.hooksPath .githooks
```

The `commit-msg` hook then deletes attribution lines from your message as you
commit, and refuses the commit if any is left (the same line turns on the fmt
and clippy `pre-commit` hook). Claude Code sessions run that line themselves at
start, unless a hooks path is already set in their environment, and read
`.claude/settings.json`, which turns the tool's own commit and pull request
attribution off. The Attribution check in CI fails a pull request whose title,
body or commits carry attribution, or whose commits name the tool as author or
committer, and is required for merge. And a squash merge takes its message from
the pull request's title and body, never from the branch's commits. What counts
as attribution is in `.config/attribution-patterns.txt`, and
`scripts/attribution-check.sh` is the one script the hook and CI run.

## Before submitting

Run the local check script, which mirrors CI:

```bash
./scripts/pre-commit-check.sh          # fmt + clippy + unit tests
./scripts/pre-commit-check.sh --quick  # fmt + clippy only
```

Or the steps by hand:

1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --all --lib` (unit tests; no database or Redis needed)

`AGENTS.md` and the skills in `.agents/skills/` guide coding agents. Their
facts block is generated from the source and CI fails when it drifts; refresh it
with `UPDATE_AGENT_GUIDE=1 cargo test -p trovato-kernel --test agent_guide_test`.

Before writing a test, decide its scope and pick the lightest tool that
covers it: [docs/testing-pyramid.md](docs/testing-pyramid.md).

### How to test fast

Once per checkout, build the WASM fixture plugins the integration tests load,
and have PostgreSQL and Redis reachable at `$DATABASE_URL` and `$REDIS_URL`
(`docker compose up`, see "Integration tests need PostgreSQL and Redis" below):

```bash
./scripts/ci-build-plugins.sh
```

Then two commands, and no others:

```bash
./scripts/test-changed.sh   # while iterating: only the tests your change touches
./scripts/test-all.sh       # once, before you finish: every test, in parallel lanes
```

`test-changed.sh` runs the unit tests of every crate with a changed file and the
integration targets the change selects (the script's header has the rules; name
targets yourself with `./scripts/test-changed.sh front_page_test`). It is the
inner loop only. `test-all.sh` builds every test binary once, runs the
integration binaries in three lanes at once (each with its own database,
`<name>_lane<k>`, and Redis index, so they share nothing), and runs the unit
and doc tests beside them. After touching `crates/kernel-test-common` or another
shared fixture, run `./scripts/test-all.sh --lanes 1`: one lane on
`$DATABASE_URL` itself, the single database run "The local gate is stronger than
CI" below asks for. What was measured, and what each lane count saved, is in
[docs/performance/test-suite.md](docs/performance/test-suite.md).

### The local gate is stronger than CI

CI splits the integration tests across six shards with six separate
databases, to keep any one runner from exhausting its disk. A local
`cargo test --all` runs every target against **one** database, so interference
between test files through shared fixtures is visible locally and can be
invisible in CI when two files land in different shards.

**CI passing does not imply `cargo test --all` passes.** If you touch anything in
`crates/kernel-test-common` (the shared `TestApp`, which `mod common;` re-exports), or any other shared
fixture, run the full suite locally against a single database before opening the
pull request.

Shared seeders must stay concurrency-safe. Tests within a binary run in
parallel and every binary shares one database, so a plain `EXISTS` check before
an insert is a race that silently duplicates fixtures. Use a Postgres advisory
lock, as the existing seeders do.

Integration tests need PostgreSQL and Redis. `docker compose up` starts both, and
`docker compose exec postgres createdb -U trovato trovato_test` makes a database on
it. The tests connect as a role that is not a superuser, there and in CI, and must
not need one ([docs/docker-development.md](docs/docker-development.md#the-database-roles)).

The database does not have to be fresh, and you do not have to migrate it:
`createdb trovato_test`, point `DATABASE_URL` at it, and `cargo test --all` does
the rest. Running the suite twice against that same database has to pass too, so a
test owns whatever it creates. CI runs each shard's targets twice on `main` for
exactly that reason; most pull requests run them once
([docs/testing-ci.md](docs/testing-ci.md#one-pass)), so a test that cannot run
again may show only after the merge. Give fixtures unique names (`common::username`), make roles
with `common::create_test_role` so they are removed again, and register anything
else that outlives the test with `common::defer_cleanup` at the point you create
it rather than at the bottom of the body, where a failing assertion skips it.

### Push once

A push to a branch with an open pull request cancels the CI run that is going and
starts another, about 350 to 550 job minutes on runners every open pull request
shares. On 2026-12-29, 21 of 54 pull request runs were cancelled, most of them by
a newer push. So run the checks your change touches on your own machine first,
gather the fixes, and push them together. When a run is red, read every failure in
it before you push a fix: the next run finds nothing the first had not already
shown. Do not push only to save work; commit locally, or push to a branch without
a pull request.

## Changelog entries

**Write your entry in its own file, not in `CHANGELOG.md`.** Name it for your
branch, under `changelog.d/`:

```sh
echo "changelog.d/$(git rev-parse --abbrev-ref HEAD | tr / -).md"
```

The body of the file is the entry, copied into `CHANGELOG.md` verbatim when the
next release folds it in. Write it the way it should read there: prose naming a
root cause rather than a symptom, at whatever length the change deserves. The
entries already in `CHANGELOG.md` are the register to match.

This is not ceremony, it is the only way two branches can both add an entry. An
entry appended to `## Unreleased` lands on the same lines of the same file as
every other branch's, so the second one to merge conflicts, over a disagreement
that does not exist. Two fragments are two files.

If the change genuinely needs no entry, say so in the fragment rather than
leaving it out:

```sh
echo none > changelog.d/my-branch.md
```

CI's `Changelog Fragment` job fails a pull request that changes anything under
`crates/`, `plugins/` or `templates/` and adds neither. Check it before pushing:

```sh
./scripts/changelog-check.sh
```

`changelog.d/README.md` has the full format, including the optional `Category:`
header, and `scripts/changelog-fold.sh` is what the release runs.

## Upgrade notes

A change that an operator has to know about before upgrading needs a note. Write
it in its own file under `upgrading.d/`, not in `UPGRADING.md`, where the newest
entry comes first and two branches that each add one conflict. This prints the
file's name:

```sh
echo "upgrading.d/$(date -u +%Y%m%d%H%M)-$(git rev-parse --abbrev-ref HEAD | tr / -).md"
```

The file is the entry as it should read in `UPGRADING.md`: a `## ` title and its
text. [upgrading.d/README.md](upgrading.d/README.md) says what goes in it, and
the release moves it into `UPGRADING.md` with `scripts/upgrading-fold.sh`. An
entry added to `UPGRADING.md` by hand still passes, with a warning from
`scripts/changelog-check.sh`. Correct an entry that is already there in place.

## Adding a kernel migration

Create the file with the helper, never by hand:

```sh
./scripts/new-migration.sh add_widget_colour      # crates/kernel/migrations/<version>_add_widget_colour.sql
```

sqlx records a kernel migration under the 14 digit number before the first `_`
of its file name and applies pending ones in that order. Two files with one
number fail every startup with a primary key error, which shows up as dozens of
unrelated looking test failures. Versions used to be picked as the last one plus
one, so two branches open at once picked the same one. The helper's version is
the later of the UTC time to the second (`date -u +%Y%m%d%H%M%S`) and the newest
existing version (`main` holds some dated 2026-12-31), plus a random 1 to 3600
seconds. It sorts after everything already there, and two branches end up with
one version only when they start from the same second, or the same newest
version, and draw the same offset: 1 in 3600. The checks below catch that rare
case.

Three checks hold the rule:

- `migration_versions_are_unique` (a unit test in
  `crates/kernel/src/migration_rule.rs`, so `cargo test --all --lib` runs it,
  without a database) fails when two files share a version, and names both.
- `scripts/migration-version-check.sh --duplicates` does the same as the first
  step of CI's Unit tests, Test and Coverage jobs, which run the kernel's test
  suite against a database, so a shared version fails there with that message
  instead of as the primary key error in every test.
- `scripts/migration-version-check.sh`, in CI's Version Step job, fails a pull
  request with a shared version, or whose new migration does not sort after
  every migration on the `main` it merges into, or that renames or removes one already there. That keeps the
  order a fresh install applies them in equal to the order an upgraded database
  did.

When one fails, after a rebase or a merge of `main`, renumber the migrations
your branch added, never one already on `main` (an installed database records
its version). Name the stale file and every migration of your branch that sorts
after it; the helper gives them fresh versions in their present order, so one
that alters a table still runs after the one that creates it, and it refuses to
move an earlier file past a later one left behind. It needs `origin/main`, to
tell your files from `main`'s, and the check's message gives the full command:

```sh
./scripts/new-migration.sh --renumber crates/kernel/migrations/<your file>.sql [<your later file>.sql ...]
```

The migration itself must still leave the previous release working; see
[docs/design/upgrades-and-probes.md](docs/design/upgrades-and-probes.md#3-the-compatibility-rule-expand-then-contract).

## When you merge `main`

About twenty pull requests a day merge to `main`, and a branch that lives a
day conflicts in the same few files each time. `AGENTS.md`, section "When you
merge `main`", has the table: each file, its kind, and what to do. What does
not fit in a row:

- **Merge, then resolve, then regenerate.** `git fetch origin && git merge
  origin/main`; resolve the hand written files; for each generated one, take
  `main`'s version (`git checkout origin/main -- <path>`, or `main`'s side of
  a generated block) and run its command last, once everything it reads is
  merged. The command writes what your branch and `main` do together, which a
  hand merge of two outputs is not.
- **Which test guards which file.** `agent_guide_test` fails on a stale facts
  block in `AGENTS.md`, `tools_coverage_test` on a stale block in
  `docs/design/tools-coverage.md`, `performance_test` on stale files under
  `crates/kernel/tests/fixtures/performance_counts/` (one per page, visitor
  and cache state, so two branches conflict only on a page both change),
  `gather_stock_sql_test` on a stale
  `crates/kernel/tests/fixtures/stock_gather_sql.txt`, and every CI build's
  `--locked` on a `Cargo.lock` that needs an update. `cargo update --workspace`
  changes only what the merged manifests require: a dependency your branch
  added or raised in a `Cargo.toml` resolves, and the rest stays as `main`
  locked it. An update your branch made in `Cargo.lock` alone (`cargo update -p <crate>`)
  is lost with your side of the file, so run that command again after it.
- **Bot owned files.** `.config/ci-test-weights.txt` is written by
  `.github/workflows/refresh-weights.yml` from `main`'s runs, on the branch
  `ci/refresh-weights`; a feature pull request never edits it
  ([docs/testing-ci.md](docs/testing-ci.md#fixing-a-red-gate)). A new target
  runs at the `@default` weight until a refresh lists it.
  `scripts/changelog-check.sh` runs `ci-check-shared-files`
  (`crates/ci-tools/src/shared_files.rs`), which prints a warning on a pull
  request that changes it, by hand or by resolving a conflict in it, and
  nothing for the workflow's own commits or for a refresh merged in from
  `main`. It never fails the job.
- **Append only files.** In `.config/slow-tests.txt` keep both sides' lines.
  In `.config/ci-budgets.txt` the last `suite` line is the baseline: keep
  `main`'s last. A pull request may lower a number there and never raises one
  to get itself merged; only the owner approves that, on the line itself
  ([docs/testing-ci.md](docs/testing-ci.md#fixing-a-red-gate)). In `crates/kernel/migrations/` a merge never conflicts, but a
  migration of yours may no longer sort last; the Version Step job says so,
  and `./scripts/new-migration.sh --renumber` moves it
  ([above](#adding-a-kernel-migration)).
- **An upgrade note of yours in `UPGRADING.md`.** New notes go in
  `upgrading.d/` ([above](#upgrade-notes)). If your branch still has its entry
  in `UPGRADING.md` and conflicts there, copy the entry to a file in
  `upgrading.d/` and take `main`'s file
  (`git checkout origin/main -- UPGRADING.md`). It does not conflict again. If
  your branch also corrects an entry that `main` has, make that edit again.
- **Hand written lists.** In `docs/admin/inventory.md` keep both sides' rows;
  `the_inventory_lists_every_admin_route_once_in_the_group_the_registry_gives_it`
  checks the kernel table's rows against the routes (the per group counts
  above the table are checked by nothing). `crates/kernel/src/main.rs`,
  `crates/kernel/src/state.rs`, `docs/cli-reference.md` and
  `crates/kernel/tests/tenant_isolation_test.rs` conflict because each pull
  request adds a command, a field or a table row next to the last one: keep
  both, then build. `crates/kernel/src/tenant_scope/inventory.rs` keeps
  `TABLES` sorted by name, so two new tables conflict only when their names
  are neighbours; keep both in order, and the inventory tests
  (`the_registry_is_sorted_and_names_each_table_once` and the two that hold it
  to the migrations) say what is out of place. A design record that a series
  of pull requests writes in parts (`docs/design/themes.md`,
  `docs/design/hosted-tenancy.md`) gains a section per part: keep both.

## Performance tests

A change that makes a page run more statements, cache lookups or plugin calls
fails `performance_test` until the expected counts change in the same commit.
[docs/performance-tests.md](docs/performance-tests.md) covers writing one,
reading a failure and recording new counts. To see where in a request the
work happens, [Reading a trace](docs/tracing.md#reading-a-trace) in
`docs/tracing.md` shows how to run the local trace viewer and read a page's
trace.

## Coding standards

The full reference is [docs/coding-standards.md](docs/coding-standards.md). The
rules that come up most:

- All new public items need `///` doc comments; all new `.rs` files need `//!`
  module documentation.
- `.unwrap()` is not allowed in production code. Use `.expect("reason")` with a
  `# Panics` section on the enclosing function, or propagate the error.
- A new `#[allow(clippy::...)]` needs a comment explaining why.
- Use Trovato's vocabulary: category, item, tap, plugin, gather and tile
  (never taxonomy, vocabulary, node, hook, module, views or block). [docs/design/Terminology.md](docs/design/Terminology.md) has the
  full map.
- Never build SQL with `format!()`. Use SeaQuery's parameterized queries.
- All state-changing endpoints use `require_csrf`.
- Every `| safe` in a Tera template needs a `{# SAFE: reason #}` comment saying
  what already sanitized the value.

## Kernel minimality

The kernel enables; plugins implement. If it is a feature, it is a plugin. If it
is infrastructure that plugins depend on, it is kernel.

A new table, in the kernel or in a plugin, is added to `TABLES` (and `EXPORT_ORDER` if it holds site data) in
`crates/kernel/src/tenant_scope/inventory.rs`, and to the Inventory in
[docs/design/hosted-tenancy.md](docs/design/hosted-tenancy.md); a unit test fails
naming the table until it is.

Every site has its own item types, so a statement that looks a type up says for
which site: `JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE` in SQL,
`ItemType::find_by_type` in Rust. `definitions_read_by_site_test` fails when code
reads the two tables without one.

A new service in `crates/kernel/src/services/` has to answer one question: does
another kernel subsystem depend on this, or only feature routes? If only feature
routes, it belongs in a plugin. The pull request template asks this, and
[docs/kernel-minimality-audit.md](docs/kernel-minimality-audit.md) has the full
reasoning and the current inventory.

## The plugin contract is frozen

The plugin boundary (the WIT surface, the `trovato-sdk` crate, the manifest
semantics, the error vocabularies) does not change before 1.0. Additive changes
are possible; breaking ones are not.

Note that the tooling cannot enforce this on its own right now. Under SemVer's
0.x rules a breaking change is permitted by a minor bump, so the `SDK Semver
Gate` job will not fail one until the project reaches 1.0.0. Until then it is
held by review. If your change touches the SDK's public surface, say so in the
pull request.

When a comment or doc records which release added part of the contract, it
names the release the addition ships in: "Added by B273 in 0.106.0". For a
change you are making now that is the version `Cargo.toml` names, because
`Cargo.toml` names the next release; never write "after" it.
`scripts/provenance-check.sh` fails a line that names a release past
`Cargo.toml`'s or one that was never tagged, in CI and in `scripts/pre-commit-check.sh`. See
[docs/design/Versioning.md](docs/design/Versioning.md#saying-which-release-added-something).

## Versioning

Trovato has one version number, and everything carries it: the kernel, the SDK,
every plugin, every manifest, and the plugin API tuple. Do not bump one of them
on its own. [docs/design/version-map.md](docs/design/version-map.md) lists every
place that moves together.

The version in `Cargo.toml` is the next release, not a count of changes. A
pull request raises it only when it still equals the newest `v*` tag, which
makes that pull request the first change after a release; once raised it is
never raised again before it is tagged. A new host function or manifest key
belongs to the version `main` already heads for. A change that would need a
MAJOR while `main` heads for a MINOR is a stop for the maintainer, not a second
bump. `scripts/version-check.sh` enforces this in CI.

## Releases

Every tag gets a GitHub Release, with that version's `CHANGELOG.md` section pasted
into the notes. This is not decoration: it is the update channel. GitHub serves
`https://api.github.com/repos/jeremyandrews/trovato/releases/latest` and
`https://github.com/jeremyandrews/trovato/releases.atom` for free, and the kernel's
update check reads the first of them. A tag with no Release is a release no site
learns about.

**A security release's title starts with `[security]`.** For example:

```
[security] 0.99.2 — session fixation in the recovery flow
```

That single convention is the whole difference between "a newer version exists" and
"act now": the latest-release JSON says what the newest version is and has no field
for urgency, so the signal lives in the one field a human writes deliberately. The
kernel reads it (`crates/kernel/src/update_status.rs`, `is_security_title`) and the
admin dashboard styles the banner as an alarm rather than a notice.

The prefix has to lead. A title merely *mentioning* security is not a security
release, or every release note that says the word becomes an emergency.

## Licensing your contribution

Trovato is dual licensed under MIT and Apache-2.0.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
