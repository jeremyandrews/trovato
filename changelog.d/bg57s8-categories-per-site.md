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
`UPGRADING.md`. Every site shows after it what it showed before, with one rare
exception that the upgrade note names. SQL of your own
that finds a category by its machine name alone has to name the site.

**`trovato config export` without `--site` writes the main site's content only**, of
every kind: it wrote every site's items, aliases, menu links, tiles and files, and no
install could load the set. It names each other site with the command that exports it.
An install of one site exports what it did. `trovato config import` without `--site`
leaves a tag stored on another site as it is, with a warning for each site, and
refuses a tag whose parent is another site's before it writes anything.

A feed no longer prints the label of another site's tag, or of a tag in a category of a
group its reader may not see, when an entry holds the tag's id in some field. The API
that locks content while it is edited takes no lock of the type `category`, which
nothing used.

An export names a category's tag type when it is not `tag`, and an import gives the
category that type. The import is refused before it writes anything when the site has no
such tag type, or when the category has tags of another type, which
`adopt-template --replace` refuses too: a tag keeps the type it was made with. A tag's
form shows the fields of the tag's own type.

A config import that would give two tags of a category one slug is refused before
it writes anything, dry run included. It used to stop half way with an error of the
database.
