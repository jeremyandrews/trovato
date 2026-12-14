# B575o causes

## `membership_never_reveals_the_networks_accounts`

The test asserted that the median time to add a known account stayed within
three times, plus 50 ms, of the time for an unknown name. The product runs
the same three statements for both (`add_member` in
`crates/kernel/src/services/blog_roles.rs`), so no code path differs. What
differs is that a known name's inserts change rows: its commit writes and
flushes the write ahead log, an unknown name's commit writes nothing. Idle,
that is a few milliseconds; with busy processes beside the test the flush
waits for the CPU and the disk, and one side takes 70 to 80 ms. The failures
went both ways (known slower in run 7 and 18 of the first series, unknown
slower in the target series), which is the signature of noise on a
measurement that was never able to be a stable one, not of a leak.

Proof: the failing runs are in `b575o-before.md`. The statements are the
same for both paths, which is the claim the product documents.

Fix: the test now counts what the add does, through the statement listener
the performance tests use. `statements_of_add` returns the normalised text of
every statement, in order, and the test asserts the known and the unknown
list are equal (and not empty). `the_membership_statement_comparison_sees_a_difference`
shows the comparison fails for a path that runs different work. Nothing was
loosened: the property (the same work for a known and an unknown account) is
asserted exactly, which the old tolerance only approximated.

## `the_installer_site_step_signs_in_another_session_under_the_lockout`

`Server::start` in `crates/kernel/tests/zz_operator_cli_test.rs` bound
`127.0.0.1:0`, read the port, released it, and gave it to `trovato serve`
through `PORT`. Between the release and the server's bind, another process
(the other lane's server, or any process asking the kernel for an ephemeral
port) can get the same port, and the server then exits with "Address already
in use". The helper is shared, so every test that starts a server there had
the window: all 11 callers of `Server::start` in that file.

Proof: `a_server_binds_its_own_port_and_reports_it` closes the window by hand:
it probes a port, releases it, binds it from a second socket and starts the
server on it, and asserts the server refuses with "address already in use".
That is the failure the CI run showed, made deterministic. The same test
then starts a server through the helper, asserts it reports a port and that
the port is held. With the `main.rs` change reverted the test fails with
`server never reported its port`, after the harness's 180 second wait for it.
The harness also pins `SITE_URL`, which would otherwise name port 0.

The 20 run series did not reproduce the race (it is rarer than 1 in 20), so
the proof is the forcing test, not a failing series.

Fix: `trovato serve` logs the address its socket holds (`bound=`) on its
startup line, and `Server::start` starts it with `PORT=0` and reads the port
from that line. No port is chosen before the bind. `zero_downtime_test` has
its own `free_port` with the same window; it is a separate helper outside
this change and named as a follow up.

## The flake gate on the changed file (CI run 49222828152)

The first version added a helper outside any test function, which makes the
gate select every test of `tenant_isolation_test`, run twice at once on one
database. Eight plugin tests failed there, and they were not stable under two
processes before this change either. Two causes, both in the tests:

- The plugin tests took a process local mutex over rows every process on the
  database shares (`plugin_status`, `plugin_blog_policy` for the fixture
  names), and `plugins_app()` deleted those rows while it set up. They now take
  a database advisory lock (`common::hold_across_processes`), and the set up
  takes the same lock.
- Each process holds a snapshot of the plugin policies and reloads it in the
  background when another process bumps the cache generation. That reload
  can publish the other process's mid test rows late, and setting a policy
  equal to the default (`Required`) stores a row but reloads nothing. The
  tests now reload the snapshot after writing their catalogue rows. The
  forcing evidence: with the lock and not the reload, `a_required_plugin_cannot_be_disabled_by_a_blog`
  failed in 7 of 24 paired runs with the snapshot holding another test's
  policy while the database said `required`; with both, 0 of 19 paired runs
  of the changed and neighbouring tests.

`statements_of_add` and the comparison check now live inside the membership
test, so the gate selects that test and the plugin tests, not the whole file.
`a_plugin_cache_value_and_variable_set_on_one_blog_are_invisible_on_another`
also failed once in a paired run (its set up deletes a fixture row that
another process may be using); it is not changed here and is named as a
follow up.
