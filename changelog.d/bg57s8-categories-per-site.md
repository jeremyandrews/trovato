Every site has its own categories. A site's owner can rename, reorder and delete
the categories of the site, and no other site sees it, the main site included.
Until now they were the main site's: a site filed its items under them and could
change none. Two sites may have a category of the same machine name and a tag of
the same slug in it.

A new site starts with its own `tags`, `topics` and `stages`, copied from the main
site without its tags. `trovato site adopt-template <site> category <id>` gives a
site a copy of any other. The workflow stages stay the main site's, and a site
cannot change its category `stages`.

**Breaking:** this upgrade needs planned downtime and a backup first: see
`UPGRADING.md`. Every site shows after it what it showed before. SQL of your own
that finds a category by its machine name alone has to name the site.
`trovato config export` without `--site` writes the main site's categories and tags
only.

A config import that would give two tags of a category one slug is refused before
it writes anything, dry run included. It used to stop half way with an error of the
database.
