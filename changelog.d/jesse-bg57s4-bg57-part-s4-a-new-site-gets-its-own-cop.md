A new site starts with its own copy of each ordinary network role, the ones
plugins seed (`category_admin`, `comment_moderator`, `media_admin`,
`redirect_admin`) and the ones an operator wrote, holding only the permissions
a site role may hold, and never the ones that spend or show the site's own AI,
which only its owner gives. Until now those roles existed only network wide, so a
site's owner had nothing to give a moderator but a role of their own making.
The copy is the site's: changing or deleting the network's role changes no
site, and nobody holds a copy until the site's owner gives it. Each copy
records the role it came from and a hash of what it held, in the new
`template_origin` table. Existing sites keep the roles they have; `trovato site
adopt-template <site> role <role>` gives one a copy, changes nothing when run
again, and with `--replace` puts the network role's permissions on the site's
role and prints what it added and removed.

The install also records what its code ships. Each item type, gather and text
format the kernel or a plugin seeds has a SHA-256 of its canonical JSON in a
generated file per owner under `crates/kernel/catalogue/`, written to the new
`catalogue_definition` table in one statement at every start. The hashes come
with the code rather than from the database, so an operator's edit of a
shipped gather is never recorded as shipped: `trovato site catalogue` reports
it as edited, and nothing overwrites it. A plugin's item type is still declared
again from the plugin at every start, as before. `catalogue_shipped_test` installs a
fresh database and fails, naming the command that rewrites the files, when a
shipped definition changes.
