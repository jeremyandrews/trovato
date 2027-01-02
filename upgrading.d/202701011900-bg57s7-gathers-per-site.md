## Every site has its own gathers

**Who this affects:** every install. This upgrade needs **planned downtime**, and
there is no way back without a backup. A single site install looks and works as
before afterwards.

**What to do:**

1. Stop every server and every other `trovato` process of the install (cron,
   queue workers).
2. Back up the database.
3. Migrate (`trovato migrate`, or start one server with `MIGRATE_ON_START`).
4. Start the servers. The first start gives the sites their gathers, once, before
   it answers a request. Servers started together wait for it. Run no other
   command, `trovato config import` included, before a server answers.

The previous release must not run beside this one, nor on the migrated database:
it reads every gather from one table, which now holds only what the code ships. To
go back, restore the backup.

**What changed:** a gather of the main site was every site's. Only the operator could
change it, and a change reached every site at once. Now each site has its own:

- A site's owner may change every gather the site uses, those that ship with the
  system and its plugins too, at `/admin/gather` on the site's host. The change is that
  site's alone.
- **A change on the main site no longer reaches the other sites.** If you kept sites
  alike by editing a gather on the main site, export it and import it into each site
  with `trovato config import --site`.
- **A gather you write on the main site is no longer on the other sites.** A site
  created later gets a copy, unless you clear **Copy to new sites** on its form. Give
  one to a site that exists with `trovato site adopt-template <site> gather <id>`.
- A gather that shipped, and that a site has changed, can be put back as shipped from
  its edit page. It could be deleted on the main site until now, which took it from
  every site. That is refused.
- Two sites may have a gather of one id, and a tile of one machine name, and a config
  import no longer stops over them.
- `trovato config import` without `--site` writes the main site's gathers. It changed a
  gather that another site has in place before.
- **Export again after the upgrade.** An export of a hosted network that an earlier
  release made without `--site` holds the gathers of every site. Imported without
  `--site` now, it makes the other sites' gathers the main site's too. Do not import such
  a set, or take the other sites' `gather_query` files out of it first.

**What happens to what you have.** Every site shows after the upgrade what it showed
before, at the same addresses. A shipped gather nobody edited stays as it is. One you
edited is copied to every site as you left it, and the shipped one is restored beneath the
copies. One you wrote on the main site is copied to every existing site. A gather a site
wrote itself stays that site's. One that lists every site's content (`network_wide`)
answers on the main site alone, as before, and no site gets a copy.

A gather of a plugin that is not one of ours stays as it is and counts as shipped,
whoever edited it last. So does one you edited of a plugin that is turned off while
migrations of the plugin wait to run, or whose folder is missing at the first start. The
log names them. A gather you wrote, whose file names a plugin of ours that does not ship
it, is yours like any other.

**Find out before you upgrade.** `trovato site catalogue` marks the shipped gathers you
edited as `edited`: each site gets a copy of those.

**When the migration stops.** It changes nothing and names the gathers when two of them
ask for one address (a route or a feed path) on one site. Until now one of the two answered
there and the other did not, by a rule that is different from here on, so the choice is
yours. Start the previous release, give one of each pair another address or delete it at
`/admin/gather`, and upgrade again. The migrations before it in the same run are done:
when the previous release does not start on them, restore the backup first.
