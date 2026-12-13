Theme fonts load from the blog's own site and never shift the page as they arrive.

A blog whose saved settings name a bundled web font (Atkinson Hyperlegible
Next, Literata, Source Serif 4, Fraunces, Newsreader, Public Sans, or a
theme's JetBrains Mono) now loads it from its own origin: its compiled sheet
declares the `@font-face` for each file the page can use, with `font-display:
optional`, and a metric matched fallback face so the system font a reader sees
first takes the same space. Every file's URL carries the first 16 hex
characters of its SHA-256, so a replaced file is linked under a new URL and
never read from a cache entry of the old one.
The page preloads the body face's roman file; a blog on system fonts, and the
stock theme, compile and render exactly as before. The theme's web monospace is
used only when the page then loads at most two web font families.
