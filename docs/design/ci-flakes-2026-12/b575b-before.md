# B575b: before the fixes

How each run was made. `scripts/ci-flake-hunt.sh` is not on `origin/main`, so
CI's run was reproduced by hand on the Mac Studio: each target's test binary
(a target runs in a process of its own in CI's shard bundle too, so its
process holds exactly what it holds there), `RUST_TEST_THREADS=4`, and a run
is two passes against one database, as the "Run integration tests" and
"Re-run integration tests on the same database" steps do. Every run starts
from a new, empty database (`postgres:16`) and an empty `redis:7`, as each CI
job does. Up to four targets ran at once, each with its own database and
Redis. A run counts as failed if either pass failed.

The first attempt ran six targets at once and 40 passes on one database; it
exhausted the Studio's ephemeral ports (`os error 49`) and its mail buckets
(`-55`), failures CI cannot have, and was thrown away.

`zz_operator_cli_test` ran its 13 installer tests only (`install` filter),
because the whole target takes 160 s a pass. The machine was shared with
other runs throughout.

| Target | Runs with a failure (of 20) | Failing tests |
| --- | --- | --- |
| contact_form_test | 0 of 20 | none |
| field_index_test | 0 of 20 | none |
| import_job_test | 0 of 20 | none |
| import_test | 0 of 20 | none |
| mail_queue_test | 0 of 20 | none |
| mail_slot_test | 0 of 20 | none |
| performance_test | 0 of 20 | none |
| plugin_mail_test | 0 of 20 | none |
| plugin_mail_to_user_test | 0 of 20 | none |
| tenant_isolation_test | 0 of 20 | none |
| token_scopes_test | 0 of 20 | none |
| user_directory_test | 0 of 20 | none |
| zero_downtime_test | 0 of 20 | none |
| zz_operator_cli_test | 0 of 20 | none |

## Evidence from CI

The 40 failed CI runs from 2026-12-09 16:00 to 2026-12-10 20:00 (UTC) and four
earlier ones were read (`gh run view --log-failed`), leaving out runs where a
broken build failed every test. Failures of listed tests:

| Test | Failed CI runs |
| --- | --- |
| `import_job_test::the_command_removes_its_upload_only_once_the_job_is_over` (line 679) | 48509108103, 48514900735, 48579431949 |
| `tenant_isolation_test::a_blog_assigns_only_its_own_roles_and_keeps_the_networks` (line 7220) | 48287661989, 48559417081, 48564666002 |
| `token_scopes_test::a_role_removed_mid_session_takes_effect_on_the_next_mcp_call` (line 345, before the retry loop was added) | 48240138196, 48287661989 |

No other listed test failed in those runs. The Studio reproduced none of the
flakes in 20 runs. Two of the three fixed failures need two things to land
within milliseconds of each other (two removers of one file; a watcher poll
between a cache warm and a read), which a machine several times faster than a
four core runner rarely lines up. The third needs Postgres to change its plan
for `role_permissions` between two reads, which follows the table's
statistics as the suite fills it, not the machine's speed, and a run that
starts from an empty database rarely reaches. Each fixed cause is therefore
proved by a forcing test instead ([b575b-red.md](b575b-red.md),
[b575b-causes.md](b575b-causes.md)).

## What these runs do not show

They ran each target in a process of its own, as CI's bundle does, but on a
database of its own: they leave out the rows the targets before it in its
shard leave behind. Twenty complete runs of a shard (every target, in the
runner's order, twice) take about four and a half hours a shard here, at 14 minutes a run. The full shard
check that was run is below: two runs of each shard holding a fixed test,
with `scripts/ci-flake-hunt.sh` once it was on `main`, plus every CI run of
this branch, each of which is one such run of all four shards.

## Each listed test alone

Each named test by itself (`--exact`), 20 runs of two passes on a fresh
database, on the code before the fixes:

| Target | Runs with a failure (of 20) | Failing tests |
| --- | --- | --- |
| import_job_test | 0 of 20 | none |
| import_test | 0 of 20 | none |
| performance_test | 0 of 20 | none |
| plugin_mail_to_user_test | 0 of 20 | none |
| tenant_isolation_test | 0 of 20 | none |
| token_scopes_test | 0 of 20 | none |
| user_directory_test | 0 of 20 | none |
| zz_operator_cli_test | 0 of 20 | none |

The listed targets named without a test (`plugin_mail_test`,
`contact_form_test`, `zero_downtime_test`, `field_index_test`,
`mail_queue_test`, `mail_slot_test`) ran alone as whole targets above.

## Full shards

Shard 1, `scripts/ci-flake-hunt.sh --runs 2 --shard 1` (fixed code):

### Flake hunt

2 run(s) of shard(s) 1, two passes each on one database, as CI runs them; 27 minutes, e4320493.

No test failed.

Shard 2, `scripts/ci-flake-hunt.sh --runs 2 --shard 2` (fixed code):

### Flake hunt

2 run(s) of shard(s) 2, two passes each on one database, as CI runs them; 31 minutes, e4320493.

No test failed.

Shard 3, `scripts/ci-flake-hunt.sh --runs 2 --shard 3` (fixed code):

### Flake hunt

2 run(s) of shard(s) 3, two passes each on one database, as CI runs them; 28 minutes, e4320493.

No test failed.

