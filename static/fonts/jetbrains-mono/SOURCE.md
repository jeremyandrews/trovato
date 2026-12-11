# JetBrains Mono

Upstream: https://github.com/JetBrains/JetBrainsMono

Version: release v2.304 (`JetBrainsMono-2.304.zip`). Static, Regular only: the code face loads no italic (the release ships its variable font as TTF only).

Licence: `OFL.txt`, from the release archive.

Files, taken as shipped and renamed:

- `roman.woff2` is `fonts/webfonts/JetBrainsMono-Regular.woff2`

SHA-256:

```
a9cb1cd82332b23a47e3a1239d25d13c86d16c4220695e34b243effa999f45f2  roman.woff2
```

The stock theme's code face (`static/css/theme.css`) is the six
`jetbrains-mono-<script>.woff2` files, added with the hosted network's front
page (#571): version 2.211, one script's subset of the variable roman each, as
Google Fonts served them to the stock theme before the site served its own
fonts.

```
9343de2ca5d9549f792e7962375af8efb0f320c7643bfd36c884b5a30e5c396f  jetbrains-mono-cyrillic-ext.woff2
4995a9a43ac659ec32fcd8b463755cd6a07b31a6e6b3894a6a153b661cf490e2  jetbrains-mono-cyrillic.woff2
49c3da6c9a2b279b0f1f860f5cfb1f5dc38d88a5c7be9c9b1837bbc4e3db6111  jetbrains-mono-greek.woff2
9c38cb2d0d2d93c1ee6e21fa78db76f13ea7e15e15cc64214c7ca89b6aaa35c4  jetbrains-mono-latin-ext.woff2
2c32b9b3ee358c119e210f6f5195f9bd34894d78a785ff2e95d60e718e400af4  jetbrains-mono-latin.woff2
d44eb1936043a56038eb02dd70b243f379bef65783f94ec12f277550720411f1  jetbrains-mono-vietnamese.woff2
```
