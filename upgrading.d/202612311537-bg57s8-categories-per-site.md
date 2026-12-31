## Every site has its own categories

**Who this affects:** every install. This upgrade needs **planned downtime**, and
there is no way back without a backup. A single site install looks and works as
before afterwards.

**What to do:**

1. Stop every server and every other `trovato` process of the install (cron,
   queue workers).
2. Back up the database.
3. Migrate (`trovato migrate`, or start one server with `MIGRATE_ON_START`).
4. Start the servers.

The previous release must not run beside this one, nor on the migrated database:
it finds a category by its machine name alone, and there is one of each site now.
To go back, restore the backup.

**What changed:** the categories of the main site were every site's. A site filed
its items under them and could change none, and a new name on the main site changed
every site at once. Now each site has its own:

- A site's owner may rename, reorder and delete the site's categories. No other site
  sees it.
- **A change to a category on the main site no longer reaches the other sites.** Give
  a site the main site's name again with
  `trovato site adopt-template <site> category <id> --replace`, which keeps its tags.
- **A category you add on the main site is not on the other sites.** A new site gets
  a copy of `tags`, `topics` and `stages`. Give a site any other with
  `trovato site adopt-template <site> category <id>`.
- The workflow stages are the main site's, as before. A site cannot change or delete
  its category `stages`.
- **`trovato config export` without `--site` writes the main site's categories and
  tags only.** It wrote the tags of every site before. Export each site with `--site`.
  A set exported before this release still imports: a tag stored on a site is
  changed there, and a category that only another site has is made on the main site,
  with a warning.
- A config import that would give two tags of one category the same slug stops before
  it writes anything, and names the file.
- Deleting a category deletes the tags that site has in it. On the main site it took
  every site's before.

**What happens to what you have.** Each site gets its own copy of every category it
could use: those of the main site with no owner, and one that belongs to a group when
the site has tags in it or the group is the site's. A site that has a category of the
name keeps its own. Machine names, tags, items, gathers and stages do not change, and
every page shows what it showed.

The migration checks first that every tag is in a category of its own site or of the
main site, and stops with a list of those that are not, with nothing changed. No
screen makes such a tag. With the version you had, delete each one or move it to a
category of its site, and migrate again.

**A plugin or script of your own** that reads the table `category` has to name the
site: join a tag to its category by `tenant_id` and `category_id`, and write
`ON CONFLICT (tenant_id, id)` in a plugin's migration. SQL a plugin runs through the
host needs no change: it is answered with the site's categories, and off a site's
host with the main site's.
