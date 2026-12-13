`e2e_invocation_test::caller_gate_rejects_undeclared_plugin_api_at_load` no
longer fails now and then with "No such file or directory" or "File exists"
when two test processes run on one machine at once, as two local shard lanes
do.

The test wrote its plugin fixture to a fixed directory in the system
temporary directory, loaded it and removed it, so a second process running
the same test wrote, loaded and removed the same directory, and one removed it
under the other. Ten more tests and two fixture helpers across the kernel's unit and integration
tests did the same with fixed names (plugin fixtures, migration files, and
"definitely absent" directories they removed to be sure), and one ran the
`trovato` command with the shared temporary directory as its working
directory. Each now takes a `tempfile` directory of its own, removed when the
test ends even if it panics; no assertion changed. A new check,
`scripts/test-temp-paths-check.sh`, run by the local gate and by CI, fails on
any statement in `crates/` or `plugins/` that names the temporary directory
without a `Uuid`, the process id or `tempfile`, apart from the lines listed
with a reason in `scripts/test-temp-paths-allowlist.txt`.

The same target also failed whenever it ran alone, with 14 of its 16 tests
panicking on "No provider set": it never installed the rustls crypto provider
its HTTP client needs, and passed in CI only beside tests that did. It now
installs it.
