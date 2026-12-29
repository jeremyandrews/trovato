A release refuses to migrate a schema that is more than one release behind, or
that belongs to a newer release, before it applies anything. A migration keeps
only the release before it working, and nothing stopped a jump over several
releases while the old servers still ran. Every completed run now records its
release in the new table `trovato_release`; a site upgraded for the first time
has no record and is not refused. A server with `MIGRATE_ON_START=false` is not
ready until `trovato migrate` has recorded its release, also when that release
has no migrations. With every server stopped,
`trovato migrate --servers-stopped` takes all the missed releases of one major
version in one run, and `trovato migrate --check` only says whether a release may
migrate the schema.

A security release is marked `Rollback floor: yes` in `UPGRADING.md`. Once it has
migrated the schema, a server older than it does not become ready, since a
rollback would reopen the hole. The AWS `deploy.sh` and `rollback.sh` refuse a
skipped release and a rollback past a floor before they change anything, and
`rollback.sh` also refuses a release older than the one before the newest deployed,
which the schema no longer supports. The image carries the labels
`io.trovato.version`, `io.trovato.previous-release` and `io.trovato.rollback-floor`.
