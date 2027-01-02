# Roadmap

<!-- version:begin -->
Trovato is at 0.108.0.
<!-- version:end -->
This page says what stands between that and 1.0, and what comes after.
[KNOWN-ISSUES.md](KNOWN-ISSUES.md) lists the main known problems; this page
is about order and intent. [docs/BACKLOG.md](docs/BACKLOG.md) is
the complete ledger: every kernel finding recorded by this tree and by the projects
built on it, verified against the code and classified as blocking 1.0, due in
1.0.x, or after, and marked where a Ritrovo row waits on it.

The "What isn't done yet" list on the trovato.rs home page is written from this
page and KNOWN-ISSUES.md, and is updated whenever either changes.

## The road to 1.0

1.0 means the CMS is finished to the standard the plugin contract already meets:
a site can be built, configured and operated through the interface.

### What Ritrovo gates

[Ritrovo](https://github.com/jeremyandrews/ritrovo) is the reference conference
site. Its audit of 2026-09-17 set all 107 promises of its design brief against the
released image and found 48 of them blocked on this kernel. By the ruling of that
date every kernel finding a blocked row waits on is a 1.0 blocker, whatever the
backlog's own test, whether a stranger deploying a public site would meet it on
day one, says about it.

There are 26 such findings, and they are not copied here, because a copy drifts.
[docs/BACKLOG.md](docs/BACKLOG.md) gives the status of each, so that is where to
see which are still open. Its
[Ritrovo unblock order](docs/BACKLOG.md#ritrovo-unblock-order) groups them into
twelve pull request series, with the rows each one unblocks and the critical path
between them. A finding that blocks only because of the ruling says so in its row,
so what the ruling costs stays visible.

Five of the 26 touch the plugin contract rather than only adding to it. A change to
what an existing host call does cannot arrive in a patch release after the tag, so
the backlog says for each whether it lands before 1.0 or as an opt-in addition
([the five](docs/BACKLOG.md#the-five-ritrovo-gates-that-are-contract-changes)).

### Security review, in public

The security findings from private development were addressed but not
independently verified. An independent review of them against a public codebase
is welcome, and [docs/security/REVIEW-BRIEF.md](docs/security/REVIEW-BRIEF.md)
is written for one: it maps the surfaces, states the invariant each is supposed
to hold and names what already pins it. That review does not gate 1.0.

Two protections a reviewer can rely on: the page builder's sanitizer
(`crates/kernel/src/content/page_builder.rs`) allows no `style` attribute, and the
default Content-Security-Policy has no `'unsafe-inline'` in `style-src`, so the
browser refuses an inline style that reaches a page some other way.

### Dependency advisories

No advisory is suppressed: the ignore list in `.cargo/audit.toml` is empty, so an
audit fails on every vulnerable crate its copy of the advisory database knows. A pull
request reads a pinned copy, which moves daily, and `main` is audited against the live
database every day. The plugin runtime is wasmtime
51.0.2. The kernel serves MCP over HTTP at `/mcp` on rmcp 3.10, with an `Origin`
check of its own against DNS rebinding. A new advisory is answered by upgrading the
crate, or by a suppression with a reason and a review date;
[docs/security-audit.md](docs/security-audit.md) has the policy.

### The remaining admin screens

**Done for config entity types.** Eighteen of the twenty have an admin screen,
languages among them at `/admin/config/languages`. The two without one are `lens`
and `vote_kind`, which are set by config import; KNOWN-ISSUES.md names their files,
with the other settings that have no screen.

The `variable` type is a key/value store rather than one thing, so there is
deliberately no generic variable editor: a setting that warrants a screen gets its
own.

`crates/kernel/tests/config_admin_coverage_test.rs` is the audit: every type either
names a path that must serve for an administrator and must not serve for a visitor,
or names the file that KNOWN-ISSUES.md lists for it. Adding a config entity type fails
that test until somebody chooses which it is, so the list cannot drift from the code.

**Stages.** `/admin/structure/stages` creates and edits stages: machine name, label,
description, visibility, default and weight, which is what the schema models. There is
deliberately no workflow membership field: the moves between stages are the
`workflow.editorial` variable, which `config import` validates and the kernel
enforces.

Items move between stages by that workflow: the admin and front end edit
forms offer the stages a user may reach, the content list has a bulk move, and
`save-item` accepts a stage, all decided by one rule in `ItemService`. New content
lands on the stage marked default. See
[docs/design/stage-workflow.md](docs/design/stage-workflow.md).
Editors read from their stage: a holder of `use stages` who switches to a stage sees
it, with Live beneath it, in search, gathers and aliases; everyone else reads Live,
and a gather's total counts only what its caller can see.

**Menus.** `/admin/structure/menus` lists a site's menus, renders each as
an indented tree, and creates, edits, reorders and deletes links, with cycle
rejection and a stated answer for what happens to a deleted link's children. The
render layer reads `menu_link` per request, so an edit shows on the next page load
without a restart. Navigation that plugins register is listed read only beside it,
because it is not rows.

### Self-service account management

**Done.** A person can delete their own account (`/user/delete`) and download their
own data (`/user/data-export`), which is how a site with open registration answers
GDPR articles 15 and 17. Deleting an account deletes its content, unless the person
ticks the box that keeps it under the anonymous author;
[docs/privacy/account-deletion.md](docs/privacy/account-deletion.md) says what
happens to each part.

### A contact form, and the three plugin surfaces it needed

**Done.** A visitor can reach the site owner: `plugins/trovato_contact` serves
`/contact`, and it is a plugin because kernel minimality puts a feature in one.
The three kernel surfaces it stands on are open to every plugin:

- **Mail.** `send-to-site-contacts`, in the `mail` host interface, sends only to the
  site's own configured address, because a host function that takes any recipient
  from its caller is a spam relay. Mailing an account or another address takes a
  capability of its own in the manifest.
- **Forms without JavaScript.** A post to a plugin's page may carry its token in a
  `_token` field instead of the `X-CSRF-Token` header. The menu registry keys a route
  by path and method, so a form can post back to its own URL.
- **The site's theme.** A plugin's response can ask to be wrapped in the site's page
  template.

`tap_theme` and `tap_preprocess_item` are declared and not dispatched, each for a
reason given in `crates/wit/kernel.wit`. KNOWN-ISSUES.md lists every tap the kernel
does not call.

### Test isolation

**Done.** `cargo test --all -- --test-threads=1` passes twice in a row against one
database that is never dropped, starting from a database that was never
migrated. On `main`, each CI shard runs its targets twice to keep it that way; most
pull requests run them once
([docs/testing-ci.md](docs/testing-ci.md#one-pass)).

It holds because of four rules:

- **A test removes what it creates, even when it fails.** `common::defer_cleanup`
  registers the teardown where the thing is created, and it runs while a failing
  assertion unwinds. Teardown at the bottom of a test's body is skipped by exactly the
  runs that have gone wrong.
- **Roles are removed too.** `/admin/people/permissions` renders every permission for
  every role on one page, so leftover roles break tests that have nothing to do with
  roles.
- **The harness needs no prepared database.** `createdb` followed by `cargo test` is
  enough, and CI does not migrate first, so a target that depends on a migrated
  database fails there.
- **CI guards growth, not only a green second run.** Some leaks break a page only
  after several passes, so each shard that runs twice compares the role count, the
  content type count and the field list of the shared `page` type between its passes,
  and fails if any of them grew.

## At 1.0: plugin registry, planned

The complete plan for the plugin registry and package format, and proof that a
Trovato site can host the registry, are part of 1.0. Whether it is built before or
after 1.0 is decided at 1.0. What a plugin author and a site owner do today is in
KNOWN-ISSUES.md,
"[There is no plugin registry](KNOWN-ISSUES.md#there-is-no-plugin-registry)".

## After 1.0

These are not 1.0 blockers. A site can be built and run without them.

### An approximate vector index

An ivfflat or hnsw index on `item_embeddings` would speed up one thing: the
`SemanticSimilarity` Gather filter, which compares vectors exactly. Nothing else
ranks items by the vectors in that table; a `ranked` filter that names
`trovato_semantic` is the same search under another name. It would not speed up site search, which is Pagefind plus
PostgreSQL full text plus AI expansion. It is done only when a real site needs it.

### Production template reloading

Templates are read once, at startup, so a template change takes a restart, in
development too. Reloading them while the server runs, safely in production, is a
small piece of work that nobody has needed yet.

## How upgrades work

Migrations only move forward. There are no down migrations, by design, and none are
planned: the way back is restoring a backup taken before the upgrade, so take one
before every upgrade. A down migration could not bring back data that an upgrade
dropped or rewrote, and a backup does.

The previous image can be redeployed on the newer schema, without touching it, only
when both of these hold: every migration of the release leaves the previous release
working, and the release is not a security release with a rollback floor. An image
older than that floor does not become ready, whatever the migrations allow.
[UPGRADING.md](UPGRADING.md#rolling-back) says which case a release is.

## How the version number moves

Everything in Trovato carries one version and moves in lock-step, so 1.0.0 is
also plugin API `(1, 0)` and an SDK 1.0.0. At that point the freeze stops being
policy and becomes something `cargo-semver-checks` can enforce, because SemVer's
rules for 1.x require a major bump for a breaking change. See
[docs/design/Versioning.md](docs/design/Versioning.md).
