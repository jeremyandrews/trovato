
Every site has its own search weights and lenses. A search weight says how much
a match in one field counts, and a lens says how an item is drawn on its page,
in a list, in a feed or among search results. Until now both belonged to a
content type's name: what was set on the main site applied to every site, and a
type only one site had could have neither. Now a change on a site, the main site
included, is that site's alone.

A site's owner sets the weights on the search page of a content type, which only
the network's administrators could open before, and can go back to the weights
the type came with. A changed weight reaches the content already there at the
next cron run; before, search ignored it until somebody pressed "Reindex".

`trovato config export --site` and `trovato config import --site` carry a site's
weights and lenses. An import whose lens names a content type that does not
exist is refused before anything is written, and a dry run says so. Before, the
dry run passed and the import stopped with part of the set written. New sites
get the main site's weights and lenses with the content types they are given, as
does `trovato site adopt-template`.

What a plugin ships still reaches every site that has not set its own. No site's
search results or pages change with the upgrade.
