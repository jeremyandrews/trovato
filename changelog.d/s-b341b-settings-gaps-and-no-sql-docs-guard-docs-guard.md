`./scripts/pre-commit-check.sh` now fails when a doc a site builder or
operator reads tells them to write to the database by hand: an `INSERT INTO`,
`UPDATE ... SET`, `DELETE FROM`, an `ALTER`, `CREATE` or `DROP` of a table,
index, database, role or extension, a `TRUNCATE`, `COPY ... FROM` or `GRANT`,
or a `psql` command, anywhere in `docs/`
(not `docs/design/`), `demo/`, a plugin's README, `README.md`, `INSTALL.md`
or `UPGRADING.md`. `CHANGELOG.md` is history and is not checked. The check is
`scripts/docs-no-sql-check.sh`.

Every setting those docs asked for by SQL now has an admin page or a `trovato`
command (Parts 2 to 4), so a new SQL line in them means a missing setting, not
a doc to copy from. The lines that have to stay, such as a plugin author's
install SQL, the kernel's own migration contract and the one time Postgres
setup before Trovato exists, are listed in `scripts/docs-no-sql-allowlist.txt`,
each with the reason it stays. An entry is matched by file and text, not line
number, so moving the line keeps it allowed and changing it fails again; an
entry that no longer matches anything fails too, so the list cannot go stale.

Two docs lost hand SQL on the way: `UPGRADING.md` no longer suggests a
`DELETE FROM file_reference` to reverse a backfill that loses no data either
way, and the tutorial's caching advice now says to make every change through
Trovato rather than to clear the cache after a `psql` write. The recovery from
a kernel migration's failed concurrent index build (`DROP INDEX CONCURRENTLY`,
in `UPGRADING.md` and `docs/deployment/upgrades.md`) stays allowed for now:
it is not a setting, and the migration runner has no command for it yet.
