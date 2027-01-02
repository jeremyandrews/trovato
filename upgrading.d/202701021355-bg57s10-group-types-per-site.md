## Every site has its own group types

**Who this affects:** every install. This upgrade needs **planned downtime**, and
there is no way back without a backup. A single site install looks and works as
before afterwards.

**What to do:**

1. Stop every server and every other `trovato` process of the install (cron,
   queue workers).
2. Back up the database.
3. Migrate (`trovato migrate`, or start one server with `MIGRATE_ON_START`).
4. Start the servers.

The previous release must not run beside this one, nor on the migrated database: it
takes the main site's group types for every site's. To go back, restore the backup.

**What changed:** a group type of the main site was every site's. A site made groups of
it and could change nothing about it, and a change on the main site changed the groups
of every site at once. Now each site has its own:

- A site's owner changes and deletes every group type of the site at
  `/admin/structure/group-types`. No other site sees it. A type is deleted only while
  no group uses it.
- **A change to a group type on the main site no longer reaches the other sites**, a
  change that closes something included. Make a site's copy as the main site's is now
  with `trovato site adopt-template <site> group_type <name> --replace`, for each site
  that is to have the change.
- **A group type you add on the main site is not on the sites you have.** A new site
  gets a copy of every one. Give a site one with
  `trovato site adopt-template <site> group_type <name>`.
- Two sites may have a group type of the same machine name.
- A list on the main site that is marked `"network_wide": true` shows a site's group,
  and what is in it, only while the site's group type has the visibility, roles and
  content types of the main site's. It leaves out the groups of a site that changed
  them.

**What happens to what you have.** Each site gets its own copy of every group type of
the main site, used or not, with its settings, roles, permissions and content types. An
item type that such a group type names and the site does not have comes with it. Groups,
members, their roles and the content of groups do not change, and who may open what does
not either.

When a site cannot have such an item type, because of a rule about names, the migration
prints a warning that names the site, the type and the rule, and goes on. The site had
no such type before.

**If the migration stops** and names a group type that both a site and the main site
have, it changed nothing. No release could save two such rows, so one came from SQL by
hand. Start the version you had, decide which rules the site's groups are to follow,
delete the other row from the table `group_type`, and upgrade again.

**If you still have to do what "Types renamed to several names" says**, do it before this
upgrade. After it, leave out the script that copies, which stops: run
`scripts/upgrade/rename-translation-type.sql` once for each site, with that site's new name.

**A plugin or script of your own:**

- On a site's host, SQL of a plugin over `group_type` finds the site's rows and no row of
  the main site's. Before, it found both.
- SQL that finds the group type of a group by its machine name has to compare the site
  too: use `group_type_of(item.tenant_id, item.type)`. It gives the machine name, label
  and settings.
- On a site, `save-group-type` refuses a new type of a name that the site has an item
  type of, one the site wrote itself included: its items would become groups. Save the
  group type first, which makes the item type, and then add the fields. It no longer
  refuses a name that the main site has. The new call
  `delete-group-type` deletes a type without groups.
