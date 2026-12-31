---
name: contributing-to-the-kernel
description: Use when changing the Trovato kernel or anything in this repository beyond one plugin. Covers where a change belongs, writing tests, the local gate versus CI, the shared test database, migrations, versioning and the changelog, and says which docs hold each detail.
---

# Contributing to the kernel

This skill holds the conventions. Each section names the doc it comes from;
read that doc for the detail. The hard rules are in `AGENTS.md`.

## Does it belong in the kernel?

The kernel enables; plugins implement. A new kernel service has to answer
whether another kernel subsystem depends on it; if only feature routes do, it
is a plugin (`CONTRIBUTING.md`, "Kernel minimality", and
`docs/kernel-minimality-audit.md`). Open an issue before anything beyond a bug
fix (`CONTRIBUTING.md`).

## Admin writes go through the invoker

A new `post`, `put`, `patch` or `delete` handler outside `/api/` makes its
change through a tool, called with `routes::web_tool::run`, even in a domain
not yet on the invoker: write the tool first (`docs/design/tools-coverage.md`,
"Adding an admin write"; the example is `admin_field_access::save`). The
pending list in `crates/kernel/tests/tools_coverage_pending.txt` never gains
a line.

## Tests

- Decide what the test asserts before choosing where it goes, and pick the
  lightest tool that covers it: a `#[test]` beside the code by default, a
  `TestApp` in `crates/kernel/tests/` only when the assertion needs Postgres,
  Redis, files, the WASM host or the HTTP surface (`docs/testing-pyramid.md`).
- A new file in `crates/kernel/tests/` needs no list: CI finds it and gives it
  to a shard (`docs/testing-ci.md`, "Where a new test goes").
- A test over 30 s, or a target over its limit in `.config/ci-budgets.txt`,
  warns. It fails CI when your change touches its file and it is more than 10%
  over, and up to that you owe a follow-up pull request that makes it faster.
  The suite over its cap fails every pull request (`docs/testing-ci.md`, "The
  budgets"). Never raise a number there, or write the owner's approval, on
  your own: make tests faster, or stop and ask.

## The shared test database

Read `docs/testing-ci.md` before writing an integration test. What it and
`CONTRIBUTING.md` ask:

- Tests within a binary run in parallel, every binary shares one database,
  and the suite runs twice against it. A test owns what it creates:
  unique names (`common::username`), roles from `common::create_test_role`,
  and `common::defer_cleanup` registered where the thing is created.
- A target passes alone on a fresh database. If it needs a plugin's tables it
  calls `common::ensure_plugin_tables`; it never relies on a target that sorts
  before it.
- Tests that share site wide state take a `static` lock and hold it through
  cleanup with `common::hold_until_cleanup`.
- Shared seeders stay safe under concurrency: a Postgres advisory lock, not an
  `EXISTS` check before an insert.

## The local gate and CI

- `./scripts/pre-commit-check.sh` mirrors every CI job that needs no
  infrastructure; `--quick` is fmt and clippy only (`CONTRIBUTING.md`).
- CI splits the integration targets over six shards with a database each, so
  interference between files through shared fixtures can pass CI and fail a
  local `cargo test --all` on one database. A change to
  `crates/kernel-test-common/` or any shared fixture is checked with the full
  suite locally (`CONTRIBUTING.md`, "The local gate is stronger than CI").
- CI skips Markdown only changes, except the Markdown files a test reads;
  those are listed in the trigger filters of `.github/workflows/ci.yml`, and
  `scripts/ci-check-md-inputs.sh` checks the list.
- A change that makes a page do more work updates `performance_test` in the
  same commit (`docs/performance-tests.md`).

## Migrations

Every migration leaves the previous release working: expand now, contract in a
later release. `crates/kernel/src/migration_rule.rs` enforces the list of what
is allowed when (`docs/design/upgrades-and-probes.md`, section 3).

Create a kernel migration with `./scripts/new-migration.sh <name>`, never by
hand: it picks a version that sorts after every existing one, with a random
offset, so a branch open at the same time picks the same one only by a 1 in 3600
chance. The unit test `migration_versions_are_unique` and
`scripts/migration-version-check.sh --duplicates` fail on two files with one
version, and `scripts/migration-version-check.sh` also fails a branch whose new
migration no longer sorts after `main`'s. Either way, renumber the files your
branch added, the stale one and every later one, with
`./scripts/new-migration.sh --renumber <file>...`, never one already on
`main` (`CONTRIBUTING.md`, "Adding a kernel migration").

## Versioning and the plugin contract

- One version for everything, in `[workspace.package]` of `Cargo.toml`; it
  names the next release. Raise it only when it still equals the newest `v*`
  tag; `scripts/version-check.sh` enforces this, and `scripts/sync-version.sh`
  writes it everywhere else (`docs/design/Versioning.md`).
- The plugin contract changes only by addition before 1.0. A change to the
  SDK's public surface is said in the pull request (`CONTRIBUTING.md`, "The
  plugin contract is frozen").

## The changelog

One fragment per pull request under `changelog.d/`, named for the branch, its
body the entry as it should read in `CHANGELOG.md`; `none` when no entry is
needed. `./scripts/changelog-check.sh` checks it (`CONTRIBUTING.md`,
"Changelog entries", and `changelog.d/README.md`).

A change that an operator has to know about before upgrading also adds a note
under `upgrading.d/`, never an entry in `UPGRADING.md` (`CONTRIBUTING.md`,
"Upgrade notes", and `upgrading.d/README.md`).

## Style

`docs/coding-standards.md` is the reference; `CONTRIBUTING.md` lists the rules
that come up most.
