Trovato bundles its theme fonts, with their licences checked in CI.

`static/fonts/` now holds the seven families the themes may load:
Atkinson Hyperlegible Next, Literata, Source Serif 4, Fraunces, Newsreader,
Public Sans and JetBrains Mono. Each is the upstream WOFF2 as shipped, under
the SIL Open Font License 1.1, with its full licence text, a `SOURCE.md`
naming the upstream file and SHA-256 of each font, and a row in
`static/fonts/LICENCES.md`. The stock theme's Inter and JetBrains Mono
subsets now have the same record. `scripts/check-font-licences.sh` runs in
the local gate and in CI. It fails a family whose licence is not OFL 1.1,
Apache 2.0, MIT or CC0 by a fingerprint of the licence terms, or that has
text above the terms other than copyright lines and the licence's own
pointers. It also fails a font whose checksum differs from its `SOURCE.md`,
a listed font that is missing, any other file (hidden ones included), a
symbolic link, and a family missing from the table.

The kernel's font table now charges the measured sizes instead of
estimates, so the theme font budget refuses and accepts by what a page
really loads. `static/fonts/metrics.toml` holds each face's metric matched
fallback overrides (size, ascent, descent and line gap against Arial,
Georgia or Courier New), and a test recomputes them from the files. No
page loads the new fonts yet.
