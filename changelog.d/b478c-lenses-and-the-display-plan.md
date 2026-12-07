The item page now draws through the display plan and the `full` lens. Fields
appear in the item type's field order instead of the alphabetical order of
their machine names. Apart from that order, and from the cleaning of plugin
view output below, the fields an item page draws are byte for byte what they
were: a test pins the article and the page builder stylesheets of twelve
items of six types, as a visitor and as an administrator, against snapshots
taken on the previous renderer, with no view plugin loaded. An item with two
page builder fields now takes its page root values and its stylesheet order
from the one first in field order. Every item page also carries a new edge
cache tag per lens it was drawn with, `lens:<type>.full` and the tag of any
lens a referenced item is drawn through, so saving a lens's configuration
purges the pages that show it.

A plugin's `tap_item_view` answer that is a string of HTML is now cleaned
before the page prints it, with a new sanitiser policy, `Policy::Display`: no
script, no event handler, no `javascript:` address, no form, no style, no
frame. Its JSON-LD blocks survive, parsed and printed again so they cannot
close their element, after the cleaned markup. The navigation `trovato_book`
and `trovato_series` print, and `trovato_seo`'s metadata, keep their markup.

A new configuration entity, `lens.<item_type>.<lens>`, sets the fields, field
groups and layout an item type is shown with in a lens: each field's look,
label position, group and region, validated strictly on save and read
leniently, so a configuration that stops matching its type is drawn as far as
it can be and never fails a page or a start. It travels with `trovato config
export` and `import`; it has no admin screen yet. A type with none is drawn
through its generated default. `full` is the only lens this release.

The stock item templates moved to `templates/lens/full.html`,
`lens/full--page.html` and `lens/full--blog.html`, and walk the display tree
(`display`); `children` and `plugin_output` keep their meanings. A theme's
`elements/item--<type>--<id>`, `elements/item--<type>` or `elements/item`
template still takes precedence at its level, so no theme override changes.
Templates under `lens/`, `looks/` and `spreads/` are checked as they load: one
that prints anything unescaped but the tree's markup or the cleaned plugin
output is disabled with an error naming it, and the page uses the next
template; a theme's display template that fails that check, or does not
parse, gives way to the template of the same name it overrides. The stock
stylesheet lays out the `two_column`, `media_left`, `media_top` and
`overlay` layouts. `trovato cache clear --kind lenses` reloads the lens
configurations on every server.
