Every site has its own item types. A site's owner can change any type the site
uses, the page and a plugin's types included, and the change is that site's
alone. Until now the types belonged to the network: a site read the main site's
rows as they were, could change none, could not even use a name the network had
taken, and a field added on the main site appeared on every site at once. The
first change to a type that came with the system or a plugin now gives the site
its own copy, and the type stays as shipped for everybody else. The type list
marks what a site changed, and the type's edit page puts it back as shipped; the
items stay and keep what they hold. A plugin's update still reaches a changed
type: a field the new version adds appears beside the site's own changes.

A type written on the main site is now a template. A new site gets a copy of
each, and `trovato site adopt-template <site> item_type <type>` gives one to a
site that exists.

An item of a type a site had written itself was found by its title and main text
only, because the database looked the type up by its name among the network's
and found none. Every such lookup, in the database and in the code, now asks for
the type of the item's own site, and the search index of those items is built
again after the upgrade. A test fails when new code reads the item
types without a site.

A gather filters and sorts a field as the item's own site defines it, also when
the main site has another kind of field of that name. The lists of types are in
one fixed order, by label. The main site can no longer delete a type that came
with the system or a plugin.

This upgrade needs planned downtime and a backup first: see `UPGRADING.md`. Every
site has the same types after it as before.
