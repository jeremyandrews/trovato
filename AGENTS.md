# Trovato: a guide for coding agents

Trovato is a content management system written in Rust, on PostgreSQL, which
stores content as JSONB, and Redis. Features are plugins: WebAssembly modules
that each run in their own sandbox and reach only the host interfaces their
manifest declares ([README.md](README.md)). The kernel
enables; plugins implement ([CONTRIBUTING.md](CONTRIBUTING.md#kernel-minimality)).

Two skills hold the conventions for the two kinds of change:
`writing-trovato-plugins` and `contributing-to-the-kernel`, in `.agents/skills/`.
The facts at the end of this file are generated from the source and checked by
CI, so trust them over your memory of the API.

## Layout

- `crates/kernel/`: the kernel, the `trovato` binary (`crates/kernel/src/main.rs`
  holds the CLI) and most integration tests (`crates/kernel/tests/`).
- `crates/kernel/migrations/`: kernel SQL migrations.
- `crates/plugin-sdk/` and `crates/plugin-sdk-macros/`: `trovato-sdk`, what a
  plugin builds against.
- `crates/wit/kernel.wit`: the plugin contract, every host function and tap.
- `crates/kernel-test-common/`: the shared test fixture (`TestApp`), which a test
  file reaches as `mod common;`.
- `plugins/`: the in tree plugins, one crate each, built for `--target wasm32-wasip1`.
- `templates/` and `static/`: Tera templates and assets.
- `docs/`: everything else; `docs/design/` holds the design records.
- `changelog.d/`: one changelog fragment per pull request.
- `upgrading.d/`: one file per upgrade note, until a release folds them into
  `UPGRADING.md`.
- `scripts/`: the local gate and the CI scripts.

## Commands

```sh
cargo build                                   # the kernel
./scripts/pre-commit-check.sh                 # fmt, clippy, docs, unit and doc tests
./scripts/pre-commit-check.sh --quick         # fmt and clippy only
./scripts/pre-commit-check.sh --full          # adds a release build and the WASM plugins
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --all --lib                        # unit tests, no database or Redis
```

Testing, in two commands ([CONTRIBUTING.md](CONTRIBUTING.md#how-to-test-fast)).
Run `./scripts/ci-build-plugins.sh` once per checkout first:

```sh
./scripts/test-changed.sh                     # the inner loop: only what your change touches
./scripts/test-all.sh                         # the last step: every test, in parallel lanes
```

CI's Flake gate runs on the pull request; run `./scripts/flake-gate.sh --test <target> <test>` locally only to reproduce a failure CI reported, for that test alone.

The full suite needs PostgreSQL and Redis (`docker compose up` starts both):
`docker compose exec postgres createdb -U trovato trovato_test`, point
`DATABASE_URL` at it, then `cargo test --all`. The tests connect as a role that is
not a superuser and must not need one
([docs/docker-development.md](docs/docker-development.md#the-database-roles)).
The database need not be fresh or migrated ([CONTRIBUTING.md](CONTRIBUTING.md#the-local-gate-is-stronger-than-ci)).
CI runs the integration targets in six shards with a database each, twice on
`main` and once on most pull requests;
[docs/testing-ci.md](docs/testing-ci.md) says how.

Refresh the generated facts below after changing what they list:

```sh
UPDATE_AGENT_GUIDE=1 cargo test -p trovato-kernel --test agent_guide_test
```

## Push once

Each push to a branch with an open pull request cancels its running CI and starts
another, on runners every pull request shares
([CONTRIBUTING.md](CONTRIBUTING.md#push-once)). So:

- run the checks your change touches locally, gather the fixes, and push once;
- when CI is red, read every failure of the run before pushing a fix;
- do not push only to save work.

## Adding a route or an admin screen

CI opens every admin page in two modes, light and right to left, on a pull request
that changes no stylesheet, none of `tests/admin-a11y/` and nothing else those
checks run on; `main` adds dark and 320 px wide. Before pushing a change to an
admin page, run the mode it could break, with the site and the variables of
[docs/admin/accessibility.md](docs/admin/accessibility.md#what-checks-it):
`npx playwright test --project=narrow axe` in `tests/admin-a11y/`.

A handler that changes site data (any `post`, `put`, `patch` or `delete`
route outside `/api/`) makes its change through `tools::invoke`, even when the
rest of its domain is not on the invoker yet. Before writing the handler,
declare a tool for just that action in the domain's file under
`crates/kernel/src/tools/` and call it from the handler through
`routes::web_tool::run`. The recipe, with a forty line skeleton, is
"Adding an admin write" in
[docs/design/tools-coverage.md](docs/design/tools-coverage.md#adding-an-admin-write);
the worked example is `admin_field_access::save` and its tool
`field_access_set` in `crates/kernel/src/tools/content_type_ops.rs`.

Import `get`, `post` and `Erase` from `crate::routes::routing`, not axum, and erase a
chained handler: `get(list).post(save.erased())`. It is what keeps the kernel
quick to compile
([docs/testing-ci.md](docs/testing-ci.md#what-the-kernel-library-costs-to-compile)).

`tools_coverage_test` fails on a state changing handler that is neither on the
invoker nor on the reviewed allowlist (`ROUTES_ALLOWED`, only for handlers that
change no site data). `crates/kernel/tests/tools_coverage_pending.txt` lists
the handlers from before the rule; it never gains a line, and the guard
`crates/ci-tools/src/bin/ci-check-pending-list.rs` fails a change that adds one.

## When you merge `main`

Most pull requests touch the files below, so a branch a day old conflicts in
them. Resolve each as its row says. "Take `main`'s" is
`git checkout origin/main -- <path>`; for a generated block in a hand written
file, keep `main`'s side of the block. A generated file is then one command,
never a hand merge. The detail is in
[CONTRIBUTING.md](CONTRIBUTING.md#when-you-merge-main).

| File | Kind | On a conflict |
|---|---|---|
| `changelog.d/` | append only | Cannot conflict: one new file per pull request ([rule](CONTRIBUTING.md#changelog-entries)). |
| `crates/kernel/migrations/` | append only | Keep both. If yours no longer sorts last: `./scripts/new-migration.sh --renumber <your file>` ([rule](CONTRIBUTING.md#adding-a-kernel-migration)). |
| `crates/kernel/tests/tools_coverage_pending.txt` | only loses lines | Take `main`'s, then `UPDATE_TOOLS_COVERAGE=1 cargo test -p trovato-kernel --test tools_coverage_test`, which deletes the lines your branch had removed. Put your handler on the invoker instead of adding a line ([rule](#adding-a-route-or-an-admin-screen)). |
| `.config/ci-test-weights.txt` | bot owned | Take `main`'s and never edit it: `.github/workflows/refresh-weights.yml` writes it. |
| `AGENTS.md`, the facts block | generated | Take `main`'s block, then `UPDATE_AGENT_GUIDE=1 cargo test -p trovato-kernel --test agent_guide_test`. The prose is hand written. |
| `docs/design/tools-coverage.md`, the generated block | generated | Take `main`'s block, then `UPDATE_TOOLS_COVERAGE=1 cargo test -p trovato-kernel --test tools_coverage_test`. |
| `crates/kernel/tests/fixtures/performance_counts/` | generated | Take `main`'s, then `TROVATO_BLESS_COUNTS=1 cargo test -p trovato-kernel --test performance_test -- --test-threads=1`. |
| `crates/kernel/tests/fixtures/stock_gather_sql.txt` | generated | Take `main`'s, then `UPDATE_GOLDEN=1 cargo test -p trovato-kernel --test gather_stock_sql_test`. |
| `Cargo.lock` | generated | Take `main`'s, then `cargo update --workspace`. |
| `.config/slow-tests.txt`, `.config/ci-budgets.txt` | append only | Keep both sides' lines; in `.config/ci-budgets.txt` `main`'s newest `suite` line stays last, and no number is raised ([rule](#hard-rules)). |
| `upgrading.d/` | append only | Cannot conflict: a new upgrade note is a file of its own ([rule](CONTRIBUTING.md#upgrade-notes)). |
| `UPGRADING.md` | hand written | Move your branch's own entry to a note in `upgrading.d/`, then take `main`'s ([rule](CONTRIBUTING.md#when-you-merge-main)). |
| `docs/admin/inventory.md` | hand written | Keep both sides' rows, then `cargo test -p trovato-kernel --lib admin_design_tests`. |
| `docs/cli-reference.md`, `crates/kernel/src/main.rs`, `crates/kernel/src/state.rs`, `crates/kernel/tests/tenant_isolation_test.rs` | hand written | Keep both sides: each pull request adds its own command, field or rows. Then `cargo build`. |
| `crates/kernel/src/tenant_scope/inventory.rs` | hand written | Keep both sides' entries, sorted by name, then `cargo test -p trovato-kernel --lib inventory`. |
| `docs/design/themes.md`, `docs/design/hosted-tenancy.md` | hand written | Keep both: each part of a series adds its own section or table row. |

`scripts/changelog-check.sh` warns, and never fails, on a pull request that
changes a bot owned file by hand (`crates/ci-tools/src/shared_files.rs`).

## Hard rules

- The plugin contract (the WIT surface, `trovato-sdk`, the manifest semantics,
  the error vocabularies) does not change before 1.0 except by addition
  ([docs/design/Versioning.md](docs/design/Versioning.md#the-contract-is-frozen-the-number-is-pre-10)).
- There is one version for everything; `Cargo.toml` names the next release and
  a pull request raises it only when it still equals the newest `v*` tag
  ([docs/design/Versioning.md](docs/design/Versioning.md#semantics)).
- Every pull request adds one fragment under `changelog.d/`, never an edit to
  `CHANGELOG.md`, and writes `none` in it when no entry is needed
  ([CONTRIBUTING.md](CONTRIBUTING.md#changelog-entries)).
- A change that an operator has to know about before upgrading adds a note under
  `upgrading.d/`, never an entry in `UPGRADING.md`
  ([CONTRIBUTING.md](CONTRIBUTING.md#upgrade-notes)).
- An entry in `KNOWN-ISSUES.md` says what the problem is, who it affects and what
  to do about it, in a few plain sentences. Leave out history, evidence and the
  reasons for past decisions. Delete an entry when its problem is fixed.
- A test owns whatever it creates and removes it, registering cleanup with
  `common::defer_cleanup` where it creates the thing, because the suite runs
  twice against one database ([CONTRIBUTING.md](CONTRIBUTING.md#the-local-gate-is-stronger-than-ci)).
- An integration target must pass alone on a fresh database and never rely on a
  target that sorts before it ([docs/testing-ci.md](docs/testing-ci.md#where-a-new-test-goes)).
- A test never flakes: it owns its rows and its temporary directory
  (`tempfile::tempdir()`), asserts no wall clock time, depends on no order or
  other test's data, and fails in CI rather than skips when a service it needs
  is missing. The flake gate runs every test a pull request adds or changes 20
  times (5 for those past a sample of 40; fewer, at least once, when that
  would outlast the slowest Test shard), two processes at once, shuffled,
  before it can merge
  ([docs/testing-ci.md](docs/testing-ci.md#tests-that-never-flake)).
- A test, target or suite over its time limit warns. A pull request at most 10%
  over a limit merges, its own tests included, and a separate follow-up pull
  request makes the tests faster; a test or target whose file it adds or changes
  fails above that, and any other at twice its limit
  ([docs/testing-ci.md](docs/testing-ci.md#the-budgets)).
- No pull request raises the suite's baseline, its cap or another number in
  `.config/ci-budgets.txt` to get itself merged. Only the owner may, with
  `approved by the owner <date>` on the new line. An agent never writes that
  phrase on its own: over the cap, make tests faster, or stop and ask
  ([docs/testing-ci.md](docs/testing-ci.md#fixing-a-red-gate)).
- A kernel migration is created with `./scripts/new-migration.sh <name>`, never
  named by hand; when its version collides or no longer sorts after `main`'s,
  renumber your branch's own file with `--renumber`, never one already on `main`
  ([CONTRIBUTING.md](CONTRIBUTING.md#adding-a-kernel-migration)).
- Every migration leaves the previous release working: expand now, contract in a
  later release ([docs/design/upgrades-and-probes.md](docs/design/upgrades-and-probes.md#3-the-compatibility-rule-expand-then-contract)).
- No `.unwrap()` in production code; use `.expect("reason")` with a `# Panics`
  section, or propagate the error ([docs/coding-standards.md](docs/coding-standards.md#unwrap-policy)).
- Never build SQL with `format!()`; use SeaQuery's parameterized queries
  ([CONTRIBUTING.md](CONTRIBUTING.md#coding-standards)).
- Every state changing endpoint uses `require_csrf`
  ([CONTRIBUTING.md](CONTRIBUTING.md#coding-standards)).
- Every state changing handler outside `/api/` changes site data through
  `tools::invoke`, and the tools coverage pending list never gains a line
  ([docs/design/tools-coverage.md](docs/design/tools-coverage.md#adding-an-admin-write)).
- Every `| safe` in a Tera template carries a `{# SAFE: reason #}` comment
  ([CONTRIBUTING.md](CONTRIBUTING.md#coding-standards)).
- A new `#[allow(clippy::...)]` carries a comment saying why
  ([docs/coding-standards.md](docs/coding-standards.md#allow-annotation-rules)).
- New public items get `///` docs and new `.rs` files get `//!` module docs
  ([CONTRIBUTING.md](CONTRIBUTING.md#coding-standards)).
- Use Trovato's words, not Drupal's: item, tap, plugin, category, gather, tile
  ([docs/design/Terminology.md](docs/design/Terminology.md)).
- A feature that only feature routes depend on is a plugin, not a kernel service
  ([CONTRIBUTING.md](CONTRIBUTING.md#kernel-minimality)).
- A change that makes a page run more statements, cache lookups or plugin calls
  updates the expected counts of `performance_test` in the same commit
  ([docs/performance-tests.md](docs/performance-tests.md)).
- Commit messages, comments, the changelog and pull requests do not name the
  tool that wrote them and carry no `Co-Authored-By` trailer
  ([CONTRIBUTING.md](CONTRIBUTING.md#ai-assisted-contributions)).

## Facts generated from the source

<!-- BEGIN GENERATED: agent facts -->
<!-- Generated from the source by crates/kernel/tests/agent_guide/mod.rs. Do not edit by hand: refresh with UPDATE_AGENT_GUIDE=1 cargo test -p trovato-kernel --test agent_guide_test -->

- Kernel version, `[workspace.package]` in `Cargo.toml`: `0.108.0`
- Plugin API, `KERNEL_API_VERSION` in `crates/kernel/src/plugin/mod.rs`: `(0, 108)`, declared in a manifest as `api_version = "0.108"`
- CLI subcommands, from `crates/kernel/src/main.rs`:
  - `trovato aggregates`: `rebuild`
  - `trovato ai`: `off`, `on`, `status`
  - `trovato cache`: `clear`
  - `trovato config`: `export`, `import`
  - `trovato doc`: `convert`
  - `trovato domain`: `check`, `rewrite-links`
  - `trovato drupal`: `extract`
  - `trovato export`: `books`, `groups`, `users`
  - `trovato files`: `migrate-to-s3`
  - `trovato generate`
  - `trovato import`
  - `trovato install`
  - `trovato item`: `delete`, `revision-delete`
  - `trovato locale`: `import`
  - `trovato mail`: `limits`, `suppress`, `suppressed`, `unsuppress`
  - `trovato message`: `send`
  - `trovato migrate`
  - `trovato plugin`: `check`, `disable`, `enable`, `install`, `list`, `migrate`, `new`, `policy`, `site-tables`, `uninstall`
  - `trovato queue-runner`: `disable`, `enable`, `show`
  - `trovato references`: `rebuild`
  - `trovato search`: `rebuild`
  - `trovato serve`
  - `trovato site`: `adopt-template`, `catalogue`, `create`, `disable`, `domain`, `enable`, `item`, `limits`, `member`, `plugin`, `role`, `static`
  - `trovato stage`: `discard`, `list`, `prune-publishes`, `publish`, `publishes`, `review`, `undo`
  - `trovato theme`: `offer`, `set`
  - `trovato user`: `create`, `replay-erasures`, `reset-password`, `reset-second-factor`, `role-add`, `role-remove`, `roles`, `unlock`
- Host interfaces a manifest may list in `host_interfaces`, with their functions, from `crates/wit/kernel.wit`:
  - `ai-api`: `ai-request`
  - `cache-api`: `get`, `invalidate-tag`, `set`
  - `crypto-api`: `constant-time-eq`, `hmac-sha256`, `random-bytes`, `sha256`, `sign-jwt-es256`
  - `db`: `batch`, `delete`, `execute-raw`, `insert`, `insert-many`, `query-raw`, `search-index-enqueue`, `select`, `similarity-search`, `store-embedding`, `update`, `upsert`
  - `doc-convert`: `convert-file`
  - `geo`: `geocode`
  - `group-api`: `add-relationship`, `allows`, `delete-group-type`, `group-directory`, `group-info`, `group-members`, `group-types`, `has-permission`, `is-member`, `member-roles`, `my-groups`, `remove-relationship`, `save-group-type`
  - `http`: `http-close`, `http-open`, `http-read`, `request`
  - `item-api`: `delete-item`, `delete-translation`, `get-item`, `list-translations`, `query-items`, `save-item`, `save-translation`, `search-items`, `visible-items`
  - `logging`: `log`
  - `mail`: `send-to-address`, `send-to-site-contacts`, `send-to-user`
  - `message`: `message-send`
  - `plugin-api`: `caller`, `invoke`, `plugin-exists`
  - `query`: `run`
  - `queue`: `enqueue`, `push`, `push-to`
  - `request-context`: `get`, `set`
  - `text-format`: `filter-text`
  - `timer`: `cancel`, `get`, `set`
  - `user-api`: `current-user-has-permission`, `current-user-id`, `find-user-by-name`, `find-users-by-name-prefix`, `load-users`
  - `variables`: `get`, `set`
  - `vocabulary`: `add-tag`, `create-owned`, `find-tags`, `list-owned`
  - `vote`: `cast`, `retract`
- Taps a plugin may export, from `crates/wit/kernel.wit` (the exported symbol is the snake case name): `tap-account-recovery`, `tap-admin-nav`, `tap-ai-request`, `tap-assistant-context`, `tap-assistant-scopes`, `tap-cache-purge`, `tap-categories-term-delete`, `tap-categories-term-insert`, `tap-categories-term-update`, `tap-chat-actions`, `tap-comment-access`, `tap-comment-delete`, `tap-comment-insert`, `tap-comment-update`, `tap-component`, `tap-cron`, `tap-disable`, `tap-enable`, `tap-field-access`, `tap-field-kinds`, `tap-field-render`, `tap-field-validate`, `tap-form-ajax`, `tap-form-alter`, `tap-form-submit`, `tap-form-validate`, `tap-gather-extend`, `tap-group-relationship`, `tap-install`, `tap-item-access`, `tap-item-delete`, `tap-item-info`, `tap-item-insert`, `tap-item-presave`, `tap-item-update`, `tap-item-update-index`, `tap-item-view`, `tap-item-view-alter`, `tap-menu`, `tap-page`, `tap-perm`, `tap-preprocess-item`, `tap-queue-info`, `tap-queue-worker`, `tap-ranked-candidates`, `tap-slot-file-scan`, `tap-slot-form-human-check`, `tap-slot-geo-geocode`, `tap-slot-mail-transport`, `tap-slot-message-send`, `tap-slot-text-translate`, `tap-theme`, `tap-timer`, `tap-tool`, `tap-tools`, `tap-uninstall`, `tap-user-delete`, `tap-user-export`, `tap-user-login`, `tap-user-logout`, `tap-user-register`, `tap-user-update`, `tap-vocabulary-owner-access`, `tap-vote`
- Manifest `[capabilities]` keys, from `PluginCapabilities` in `crates/kernel/src/plugin/info_parser.rs`: `ai_background`, `db_tables`, `host_interfaces`, `http_max_transfer`, `item_background`, `mail_addresses`, `mail_users`, `public_functions`, `raw_sql`, `site_tables`, `user_directory`
- Plugin error codes, from `crates/plugin-sdk/src/host_errors.rs` (meanings in `docs/plugin-error-codes.md`):
  - `ERR_MEMORY_MISSING = -1`, `ERR_PARAM1_READ = -2`, `ERR_PARAM2_OR_OUTPUT = -3`, `ERR_PARAM3_READ = -4`
  - `ERR_NO_SERVICES = -10`, `ERR_DDL_REJECTED = -11`, `ERR_SQL_FAILED = -12`, `ERR_SERIALIZE_FAILED = -13`, `ERR_PARAM_DESERIALIZE = -14`, `ERR_INVALID_IDENTIFIER = -15`, `ERR_TABLE_NOT_DECLARED = -16`, `ERR_RAW_SQL_NOT_DECLARED = -17`
  - `ERR_AI_NO_PROVIDER = -20`, `ERR_AI_REQUEST_FAILED = -21`, `ERR_AI_RATE_LIMITED = -22`, `ERR_AI_INVALID_REQUEST = -23`, `ERR_AI_AUTH_FAILED = -24`, `ERR_AI_PROVIDER_ERROR = -25`, `ERR_AI_BUDGET_EXCEEDED = -26`, `ERR_AI_PERMISSION_DENIED = -27`, `ERR_AI_BACKGROUND_DENIED = -28`, `ERR_AI_DISABLED = -29`
  - `ERR_HTTP_REQUEST_FAILED = -30`, `ERR_HTTP_TIMEOUT = -31`, `ERR_HTTP_INVALID_URL = -32`, `ERR_HTTP_RESPONSE_TOO_LARGE = -33`, `ERR_QUEUE_INVALID_PAYLOAD = -34`, `ERR_QUEUE_INVALID_OPTS = -35`, `ERR_QUEUE_INSERT_FAILED = -36`, `ERR_HTTP_HANDLE_INVALID = -37`, `ERR_HTTP_STREAM_READ_FAILED = -38`, `ERR_HTTP_TRANSFER_BUDGET = -39`
  - `ERR_HTTP_TOO_MANY_HANDLES = -40`, `ERR_AI_OPERATION_UNSUPPORTED = -41`, `ERR_QUEUE_PUSH_REFUSED = -42`
  - `ERR_MAIL_NOT_CONFIGURED = -50`, `ERR_MAIL_NO_RECIPIENT = -51`, `ERR_MAIL_INVALID_REQUEST = -52`, `ERR_MAIL_ATTACHMENT_TOO_LARGE = -53`, `ERR_MAIL_SEND_FAILED = -54`, `ERR_MAIL_RATE_LIMITED = -55`, `ERR_MAIL_USERS_DENIED = -56`, `ERR_MAIL_RECIPIENT_UNAVAILABLE = -57`, `ERR_MAIL_OPTED_OUT = -58`, `ERR_MAIL_ADDRESS_DENIED = -59`
  - `ERR_ITEM_ACCESS_DENIED = -60`, `ERR_ITEM_BACKGROUND_DENIED = -61`, `ERR_ITEM_NOT_FOUND = -62`, `ERR_ITEM_WRITE_DEPTH = -63`, `ERR_ITEM_SERVICE_UNAVAILABLE = -64`, `ERR_ITEM_INVALID_FIELDS = -65`, `ERR_MAIL_ADDRESS_INVALID = -66`, `ERR_ITEM_SEARCH_IDS_TOO_MANY = -67`, `ERR_ITEM_VISIBLE_IDS_TOO_MANY = -68`, `ERR_ITEM_CHANGED = -69`
  - `ERR_TEXT_FORMAT_NOT_PERMITTED = -70`, `ERR_TEXT_FORMAT_UNKNOWN = -71`, `ERR_TEXT_FORMAT_TOO_LARGE = -72`, `ERR_USER_DIRECTORY_DENIED = -73`, `ERR_USER_IDS_INVALID = -74`, `ERR_USER_IDS_TOO_MANY = -75`, `ERR_USER_NAME_INVALID = -76`, `ERR_USER_NAME_PREFIX_INVALID = -77`, `ERR_ITEM_ADDRESS_TAKEN = -78`
  - `ERR_QUERY_INVALID = -80`, `ERR_QUERY_BOUND = -81`, `ERR_DB_BATCH_TOO_LARGE = -82`, `ERR_CRYPTO_KEY_UNMAPPED = -83`, `ERR_CRYPTO_KEY_INVALID = -84`, `ERR_CRYPTO_JWT_INVALID_JSON = -85`, `ERR_CRYPTO_JWT_ALG_OVERRIDE = -86`, `ERR_DB_GUARD_UNMATCHED = -87`, `ERR_DB_CONSTRAINT = -88`, `ERR_DB_RESULT_TOO_LARGE = -89`
  - `ERR_VOCABULARY_OWNER_UNDECLARED = -90`, `ERR_VOCABULARY_INVALID = -91`, `ERR_VOCABULARY_EXISTS = -92`, `ERR_VOCABULARY_DENIED = -93`, `ERR_VOCABULARY_NOT_FOUND = -94`, `ERR_TIMER_INVALID = -95`, `ERR_TIMER_PAYLOAD_TOO_LARGE = -96`, `ERR_TIMER_REPEAT_TOO_SHORT = -97`, `ERR_TIMER_LIMIT = -98`
  - `ERR_SDK_SERIALIZE = -100`, `ERR_SDK_UTF8 = -101`, `ERR_SDK_DESERIALIZE = -102`, `ERR_SDK_OUTPUT_BUFFER_EXCEEDED = -103`
  - `ERR_GROUP_INVALID = -110`, `ERR_GROUP_NOT_FOUND = -111`, `ERR_GROUP_DENIED = -112`, `ERR_GROUP_CONFLICT = -113`, `ERR_GROUP_LIMIT = -114`, `ERR_VOCABULARY_TAG_EXISTS = -115`, `ERR_VOTE_NOT_FOUND = -116`, `ERR_VOTE_DENIED = -117`, `ERR_VOTE_INVALID = -118`, `ERR_VOTE_RATE_LIMITED = -119`
  - `ERR_DOC_NOT_FOUND = -120`, `ERR_DOC_TOO_LARGE = -121`, `ERR_DOC_NEEDS_OCR = -122`, `ERR_DOC_MALFORMED = -123`, `ERR_DOC_UNSUPPORTED = -124`, `ERR_DOC_TIMED_OUT = -125`, `ERR_DOC_DENIED = -126`
  - `ERR_MESSAGE_NOT_CONFIGURED = -130`, `ERR_MESSAGE_INVALID_RECIPIENT = -131`, `ERR_MESSAGE_INVALID_BODY = -132`, `ERR_MESSAGE_DAILY_LIMIT = -133`, `ERR_MESSAGE_RECIPIENT_LIMIT = -134`, `ERR_MESSAGE_QUEUE_FAILED = -135`
<!-- END GENERATED: agent facts -->
