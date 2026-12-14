Two tests that failed now and then under load are fixed at the cause.

`membership_never_reveals_the_networks_accounts` compared how long adding a
known and an unknown account took. The two paths run the same statements, so
the comparison measured the machine: the failures went both ways and the gaps
were tens of milliseconds against a few. It now compares the statements each
add runs, in order, for an account the blog resolves and one it does not, and
checks the known account holds the role afterwards. A control in the test
shows the comparison tells different work apart.

The installer sign in test failed with "Address already in use" because the
test harness chose a free port, released it, and started `trovato serve` on
it, and another process took the port in between. `trovato serve` with
`PORT=0` now logs the address it bound (`bound=`) in its startup line, and
the harness starts the server on port 0 and reads the port from there, so
the ten tests that start a server through the harness have no window.
