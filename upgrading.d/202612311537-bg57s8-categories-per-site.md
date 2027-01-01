## Every site has its own categories

**`trovato config export` without `--site` no longer holds every site.** It writes the
main site's content, of every kind. If you keep its output as a copy of an install of
several sites, change that now: a database backup is the copy, and each site is
exported with `--site`, into a folder of its own. The command prints one line for each
other site, with the command that exports it. `--clean` removes from the folder what an
earlier export wrote there for other sites. An install of one site exports what it did.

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
  It stops when the category's tag type would change while it has tags.
- **A category you add on the main site is not on the other sites.** A new site gets
  a copy of `tags`, `topics` and `stages`. Give a site any other with
  `trovato site adopt-template <site> category <id>`.
- The workflow stages are the main site's, as before. A site cannot change or delete
  its category `stages`.
- Deleting a category deletes the tags that site has in it. On the main site it took
  every site's before.
- A config import that would give two tags of one category the same slug stops before
  it writes anything, and names the file.
- An export names the tag type of a category, as `tag_type`, when it is not `tag`. Every
  other category's file is as it was. An import gives the category that type, and stops
  before it writes anything when the site has no such type, or when the category has tags
  of another. A file without the line, as every older set has, changes no type.

**A set exported before this release** without `--site` holds every site's content. On
an install of one site it imports as before. On an install of several sites, export
each site again after the upgrade, into a folder of its own, and keep the old set for
what you have to look up. If you import the old one all the same:

- Without `--site`, the main site's tags are written. A tag stored on another site
  stays as it is, with one warning for each site that says how many. It was changed
  before. To change such tags from files, import a folder that holds only that site's
  own files into the site.
- **Do not import the whole set with `--site`.** It stops at the main site's tags, and
  without those it copies the tags of every other site into the one you name.
- A tag whose parent is another site's tag stops the import before it writes anything,
  the dry run included. The message names both. Such a tag was deleted on its site
  after the export, as a rule: leave its file out.
- An item whose type only its own site has is refused, as before this release.
- A category that only another site has is made on the main site, with a warning.
- With `--site`, into a site made after this upgrade, a set may name a category that
  only the main site has now. The import stops before it writes anything and names the
  command that gives the site the category:
  `trovato site adopt-template <site> category <id>`. Run it and import again.

**What happens to what you have.** Machine names, tags, items, gathers and stages do
not change, and every page shows what it showed, with one exception that the last point
below names. A site that has a category of a name keeps its own. Each site gets its own
copy of:

- every category of the main site that belongs to nobody;
- a category of the main site that belongs to a group, when the site has a tag in it or
  the group is the site's. **It does not get one that belongs to a group of another
  site and holds none of its tags**; that stays on the main site alone;
- a category that only another site has, when one of the site's own tags is in it. A
  `config import` without `--site` could make such a tag, and the site did not list the
  category. When a group of the other site owns the category, it owns the copy too:
  only who administers every category, or those of every group, sees the copy, and a
  category administrator can delete it. Pages and feeds no longer print the name of
  the tag to anybody else; the edit form of an item that has the tag still does.

**A plugin or script of your own.** A plugin cannot read or write the table `category`
through the host, before or now, so a plugin's code needs no change. Its migrations and
your own scripts can:

- To add a category in a plugin's migration, write `ON CONFLICT DO NOTHING`. It works on
  this release and on the ones before. `ON CONFLICT (id)` fails now, and
  `ON CONFLICT (tenant_id, id)` works from this release on.
- To join a tag to its category, compare `tenant_id` and `category_id` both. A
  category's machine name alone finds one of each site.
