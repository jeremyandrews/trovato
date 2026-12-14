Foglio, the first Trovato base theme: one column, words only, light and dark.

Foglio sets the blog's words in the device's own serif at a readable
measure, the meta in its sans, with no rules, cards or shadows. Its front
page lists its thirty newest titles under a heading for each year. It
has three palettes, Bianco, Seppia and Inchiostro, each in light and dark,
and loads no web font unless the owner picks one. A post with no images is
17 KB gzipped, its HTML and stylesheets together.

A new `Theme accessibility` CI job checks each shipped theme on the seeded
demo content, every palette in light and dark at phone and desktop widths:
axe finds nothing, the page reflows at 320 by 256, no request leaves the
site, the page structure holds and the stylesheets, fonts and layout shift
stay within budget. `trovato theme set <host> <theme> [--settings <file>]`
sets a blog's theme and settings from the command line, checked as a save
from the appearance screen is. A theme's structural options are now classes
on `<body>`, and `theme.toml` may name a dark screenshot with
`screenshot_dark`, and how many titles a `titles` front page lists with
`titles_per_page` (ten when left out). The Docker image carries `themes/`.
