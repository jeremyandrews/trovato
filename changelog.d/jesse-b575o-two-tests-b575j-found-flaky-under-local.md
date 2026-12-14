Two tests that failed now and then under load are fixed at the cause.

`membership_never_reveals_the_networks_accounts` compared how long adding a
known and an unknown account took. The two paths run the same statements,
but a known name's writes change rows, so its commit waits on a disk flush
an unknown name's does not: milliseconds when idle, about 70 under load, and
the test failed 2 of 20 runs beside busy processes. It now compares the
statements each add runs, in order, which is what the product promises, and
a second test proves the comparison tells different work apart.

The installer sign in test failed with "Address already in use" because the
test harness chose a free port, released it, and started `trovato serve` on
it, and another process took the port in between. `trovato serve` with
`PORT=0` now logs the address it bound (`bound=`) in its startup line, and
the harness starts the server on port 0 and reads the port from there, so
every test using the harness (all of `zz_operator_cli_test`) has no window.
