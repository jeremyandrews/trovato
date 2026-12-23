From 1.0.0 on a migration never needs the servers stopped. The migration rule
refuses a kernel or plugin migration named `_incompatible_`, with or without a
contract marker; below 1.0.0 the name still works as before.

A migration statement now waits at most one second for a table lock, where it
waited ten, so no query on that table queues longer behind its wait. A
statement that times out is tried again in a fresh transaction, up to 20 tries
for each kernel file or plugin, with a doubling random backoff from 100 ms to
5 s, for kernel and plugin migrations, from `trovato migrate` and from the
migrations a server runs at start. A migration that is out of attempts fails,
naming the table it waited for and the transaction holding it when Postgres
could be asked during the wait. `trovato
migrate` takes `--lock-attempts` and `--retry-backoff-ms`, and `--lock-timeout`
now defaults to 1 second. The migrate Job manifests under `deploy/` no longer
pass the flag. `UPGRADING.md` and `docs/deployment/upgrades.md` say that every
change from 1.0.0 is staged across releases, with sensitive data in a removed
column scrubbed when it stops being read.
