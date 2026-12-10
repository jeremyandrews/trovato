# Font licences

The fonts the site serves, each family taken as shipped upstream
(docs/design/themes.md, "Fonts (part (e))"). Each directory holds the full
licence text and a `SOURCE.md` naming the upstream file of each font and its
SHA-256. `scripts/check-font-licences.sh` checks that each licence is one of
the allowed four, that the checksums match the files, and that each family
has a row here; the other columns are for people.

| Family | Files | Upstream | Version | Licence | Reserved Font Names |
|---|---|---|---|---|---|
| Atkinson Hyperlegible Next (`atkinson-hyperlegible-next`) | `roman.woff2`, `italic.woff2` (variable) | https://github.com/googlefonts/atkinson-hyperlegible-next | commit 7925f50f | OFL-1.1 | none |
| Literata (`literata`) | `roman.woff2`, `italic.woff2` | https://github.com/googlefonts/literata | 3.103 | OFL-1.1 | none |
| Source Serif 4 (`source-serif-4`) | `roman.woff2`, `italic.woff2` | https://github.com/adobe-fonts/source-serif | 4.005R | OFL-1.1 | Source |
| Fraunces (`fraunces`) | `roman.woff2`, `italic.woff2` | https://github.com/undercasetype/Fraunces | 1.000 | OFL-1.1 | none |
| Newsreader (`newsreader`) | `roman.woff2`, `italic.woff2` | https://github.com/productiontype/Newsreader | commit cfcb4f7a | OFL-1.1 | none |
| Public Sans (`public-sans`) | `roman.woff2`, `italic.woff2` | https://github.com/uswds/public-sans | v2.001 | OFL-1.1 | none |
| JetBrains Mono (`jetbrains-mono`) | `roman.woff2`; the stock theme's six `jetbrains-mono-<script>.woff2` subsets | https://github.com/JetBrains/JetBrainsMono | v2.304; subsets 2.211 | OFL-1.1 | none |
| Inter (`inter`), the stock theme's only | seven `inter-<script>.woff2` subsets | https://github.com/rsms/inter | 4.001 | OFL-1.1 | none |
