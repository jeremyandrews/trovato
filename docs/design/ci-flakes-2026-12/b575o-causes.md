# B575o causes

## `membership_never_reveals_the_networks_accounts`

The test asserted that the median time to add a known account stayed within
three times, plus 50 ms, of the time for an unknown name. The product runs
the same three statements for both (`add_member` in
`crates/kernel/src/services/site_roles.rs`), so no code path differs. A
wall clock comparison of two paths that do the same work measures the
machine, not the product: the failures in `b575o-before.md` went both ways
(the known name slower in run 7 and 18 of the first series, the unknown one
slower in the target series), and the gap was 70 to 80 ms against 5 ms,
which is what a stalled commit or a descheduled process looks like. The
measurements here do not say which of those it was, and no cause below
depends on it.

Proof: the failing runs are in `b575o-before.md`. The statements are the
same for both paths, which is the claim the product documents, and which the
rewritten test now checks directly.

Fix: the test counts what the add does, through the statement listener the
performance tests use. `statements_of_add` (nested in the test, so the flake
gate selects only this test) returns the normalised text of every statement,
in order, and the test asserts the known and the unknown list are equal and
not empty. The known accounts belong to the site's tenant, so the add
resolves them and writes their membership rows; the test checks the account
holds the role after, which an account the site cannot resolve would not.
A control in the same test shows the comparison fails for a path that runs
different work (an add refused before it looks at any account). What the
statement comparison cannot see is work outside SQL that depends on the
account; the product has none (`add_member` has no branch on the account
after the lookup), and the comparison pins the part that is observable
without a clock.

## `the_installer_site_step_signs_in_another_session_under_the_lockout`

`Server::start` in `crates/kernel/tests/zz_operator_cli_test.rs` bound
`127.0.0.1:0`, read the port, released it, and gave it to `trovato serve`
through `PORT`. Between the release and the server's bind, another process
(the other lane's server, or any process asking the kernel for an ephemeral
port) can get the same port, and the server then exits with "Address already
in use". The helper is shared, so every test that starts a server through it
had the window. Those are the ten tests that call it (the lockout test starts
two servers, which makes 11 calls): `install_creates_an_administrator_and_cron_runs`,
`cache_clear_makes_a_running_server_serve_a_direct_write`,
`a_bump_in_one_test_never_reaches_another_tests_server`,
`installer_admin_step_audits_account_created`,
`installer_forms_check_csrf_and_the_site_step_belongs_to_the_admin`,
`concurrent_installer_admin_submissions_create_one_administrator`,
`the_installer_site_step_signs_in_another_session_under_the_lockout`,
`import_runs_inside_a_running_server_and_in_process_without_one`,
`installer_admin_step_accepts_an_empty_email` and
`an_installer_admin_and_a_cli_account_with_no_mail_coexist_and_stay_empty_on_edit`.

Proof: one failure, in a local run of two lanes at once; no series here
reproduced it, so its frequency is only known to be low, and the proof is by
construction, not by a failing series. `a_server_binds_its_own_port_and_reports_it`
shows the consequence of the window: a port another process holds when the
server binds it makes `trovato serve` exit with "address already in use" (the
squatter keeps its port for the whole check, so the test has no window of its
own). It then starts a server through the helper and asserts the helper's
port is the one the server reported from its own bound socket and that the
port is held. The helper passes `PORT=0`, so there is no moment at which a
port is chosen and free; a test cannot force that absence directly, and the
test pins the product side the helper depends on: `trovato serve` with port 0
reports the address its socket holds, and that port is not available to
anyone else. With the `main.rs` change reverted (no `bound=` field) the helper
fails with `server never reported its port`. The harness also pins `SITE_URL`,
which would otherwise name port 0.

Fix: `trovato serve` logs the address its socket holds (`bound=`) on its
startup line, and `Server::start` starts it with `PORT=0` and reads the port
from that line. No port is chosen before the bind. `zero_downtime_test` has
its own `free_port` with the same window; it is a separate helper outside
this change and named as a follow up.
