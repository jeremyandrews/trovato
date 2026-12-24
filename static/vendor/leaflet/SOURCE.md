# Leaflet 1.9.4

The map library the kernel's `map` behaviour draws with
(`static/js/behaviours/map.js`, `docs/design/display.md`, "Maps"). Each file
is copied unchanged from the package Leaflet published to npm:

- Source: https://registry.npmjs.org/leaflet/-/leaflet-1.9.4.tgz
  (SHA-256 of the archive `84c65a256e50657896f54c33bd857b6849ebe94c817803be818bf32a3dde0b77`),
  the release https://github.com/Leaflet/Leaflet/releases/tag/v1.9.4
- Licence: BSD 2-Clause, `LICENSE` here, copied from the package's `LICENSE`.

The source map `leaflet.js.map` the last line of `leaflet.js` names is not
copied: only a browser's developer tools ask for it.

| File | From the package | SHA-256 |
|---|---|---|
| `leaflet.js` | `dist/leaflet.js` | `db49d009c841f5ca34a888c96511ae936fd9f5533e90d8b2c4d57596f4e5641a` |
| `leaflet.css` | `dist/leaflet.css` | `a7837102824184820dfa198d1ebcd109ff6d0ff9a2672a074b9a1b4d147d04c6` |
| `images/layers.png` | `dist/images/layers.png` | `1dbbe9d028e292f36fcba8f8b3a28d5e8932754fc2215b9ac69e4cdecf5107c6` |
| `images/layers-2x.png` | `dist/images/layers-2x.png` | `066daca850d8ffbef007af00b06eac0015728dee279c51f3cb6c716df7c42edf` |
| `images/marker-icon.png` | `dist/images/marker-icon.png` | `574c3a5cca85f4114085b6841596d62f00d7c892c7b03f28cbfa301deb1dc437` |
| `images/marker-icon-2x.png` | `dist/images/marker-icon-2x.png` | `00179c4c1ee830d3a108412ae0d294f55776cfeb085c60129a39aa6fc4ae2528` |
| `images/marker-shadow.png` | `dist/images/marker-shadow.png` | `264f5c640339f042dd729062cfc04c17f8ea0f29882b538e3848ed8f10edb4da` |
| `LICENSE` | `LICENSE` | `53e8dc25862014e4324741ca18fbe3611e11d42ef69f59f86ea8c5389647d4cb` |

The stylesheet names `images/layers.png`, `images/layers-2x.png` and
`images/marker-icon.png`; all three are served from here, so no page asks
another origin for them. A unit test (`display::map`) checks every hash in
this table against the file.
