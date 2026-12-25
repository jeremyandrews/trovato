A visitor can choose how many results a gather's page shows. The site builder writes the closed list of sizes, and "All" is offered only when every result fits under the site's cap (200, changed under Configuration); on a longer list the choice is that number and the pager reaches the rest. The choice is part of the exposed form and of the address, so it works without script.

A search that finds nothing now says so. A gather has a second text, for no matches, shown when a visitor's filter emptied the list, beside the empty text for a list with no content; both can be translated. **Behaviour change:** a gather that has not written one says "Nothing matches your filters." where it used to show its empty text. A gather tile can hide its title while it has nothing to list.

Links that lead to an item name it. "Read more", a text linked to its item and a tile's "More" carry the title in hidden text, so a list of twenty has twenty names. A row can be one link: the title's, stretched over the whole card, with every other link in the card still reachable and none inside another.

**Behaviour change:** a tile's title is an `h2` by default, where it was an `h3` that skipped a level under the page's heading. Each tile chooses `h2`, `h3`, `h4` or no title, looks the same at every level in the bundled themes, and what it lists starts one level under it. A theme should style `.tile__title`, not `.tile h3`.

A spread's `cell_width`, from which the `sizes` of its images come, has a closed grammar: a part of the content region, over a setting or per breakpoint. The region is the theme's page less the sidebars that hold a tile, as the new `[page_layout]` table of `theme.toml` declares them, and an image in one column of a lens layout is measured by that column, so browsers stop fetching images far wider than the cell. The old `100vw / columns` keeps its meaning; see `UPGRADING.md`.

The accordion and table spreads no longer print a stray piece of template source beside their rows, and editing a tile keeps the `spread`, `row` and `offset` a configuration import gave it, which the form used to drop.
