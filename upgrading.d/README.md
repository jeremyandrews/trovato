# upgrading.d

One file per upgrade note: what an operator has to know or do before moving a
running site to the next release.

**If you run a build of `main`**, read every note here as well as
[UPGRADING.md](../UPGRADING.md). They are the notes for changes not yet
released. The time each file name starts with gives the order, the newest last.

`UPGRADING.md` has the newest entry first, so two branches that both add one
there change the same line and conflict. Two files do not. This directory is a
queue: a release moves every note into `UPGRADING.md` and leaves only this
README.

## Writing one

Only a change that an operator has to know about needs a note. This prints the
name of its file:

```sh
echo "upgrading.d/$(date -u +%Y%m%d%H%M)-$(git rev-parse --abbrev-ref HEAD | tr / -).md"
```

That is the UTC time and your branch, with any `/` as `-`. Keep the name once
the file is there. If the branch has two notes, give the second a later time.

The file is the entry as it should read in `UPGRADING.md`: a `## ` title, then
its text. Say what changed, who it affects and how an operator can tell before
upgrading, in a few lines. Work that a migration can do belongs in the
migration.

```markdown
## A plugin named `example` has to be renamed

**Who this affects:** a site with a plugin of its own called `example`.

**What to do:** rename it before you upgrade.
```

Links are copied as they are, so write them as they work from `UPGRADING.md`,
at the root of the repository.

- A release that is a rollback floor has the line `Rollback floor: yes`, alone,
  in one of its notes ([RELEASING.md](../docs/RELEASING.md)). Run
  `scripts/sync-version.sh` after you add it.
- A line that `scripts/docs-no-sql-check.sh` has to allow is listed in
  `scripts/docs-no-sql-allowlist.txt` under `UPGRADING.md`, which covers the
  notes too, so the entry still holds after the fold.
- A test that reads the notes takes them from
  `crates/kernel/tests/upgrade_notes/mod.rs`, which gives `UPGRADING.md` with
  these notes in their place.

## What the fold does

`scripts/upgrading-fold.sh` puts every note above the first entry of
`UPGRADING.md`, the newest first, and deletes the files. It copies the text as
it stands, without the blank lines at the start and the end. `--dry-run` prints
what it would add and changes nothing. With no notes it does nothing.

It refuses to run, and changes nothing, when a note is empty, does not start
with a `## ` title, leaves a code block open, has a release heading (`## v1.2.3`)
outside a code block, is a symbolic link, or has another kind of name. CI does a
dry run on every pull request that adds a note.
