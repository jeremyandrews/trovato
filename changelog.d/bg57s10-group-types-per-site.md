Every site has its own group types. A site's owner can change and delete every group
type of the site, those it got from the main site among them, and no other site sees
it. Until now a group type of the main site was every site's: a site made groups of it
and could change nothing about it, neither its roles nor who may join. Two sites may
have a group type of the same machine name.

A new site starts with a copy of every group type of the main site, and
`trovato site adopt-template <site> group_type <name>` gives one to a site that is there
already. A group type that no group uses can be deleted on its screen, and by a plugin
with the new call `delete-group-type`.

**Breaking:** this upgrade needs planned downtime and a backup first: see
`UPGRADING.md`. Every site keeps its groups, members, roles and content, and who may
open what does not change. A change to a group type on the main site no longer reaches
the other sites, and a plugin's own SQL over `group_type` on a site's host finds the
site's types alone.
