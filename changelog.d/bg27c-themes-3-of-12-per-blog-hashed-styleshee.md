Each blog's theme settings now compile to a small stylesheet of its own,
served at `/_theme/<sha256>.css` on the blog's host and linked by `base.html`
after the theme sheets. The settings part (b) stored had nowhere to go: no
compiled output existed, so a text size, line length, density or font chosen
for a blog changed nothing. A save now compiles the validated settings to
custom properties (`--text-scale`, `--measure`, `--leading`, `--space-scale`,
`--font-heading`, `--font-body`, `--font-code`), built only from the kernel's
own enums, numbers and static strings, and stores the hash beside the
settings, in the same transaction, as `theme_css.<theme>` with the compiler
version and a settings revision. The theme map carries the hash, so a page
reads no row to link it. The sheet is served from a bounded memory cache keyed
by blog and hash: the blog's current hash as `public, max-age=31536000,
immutable`, any other well formed hash (another blog's, an old one, one this
binary no longer compiles) as that blog's own current sheet with
`private, max-age=300`, a malformed name as 404, and a response a later layer
adds a cookie to as `private`. A recompile stores its hash only where the
settings revision it read is still current and no newer compiler wrote the
row. `_theme` is a reserved path. Palettes, colour, light and dark come in a
later part; the sheet carries no colour yet.

`base.html` also links each theme's own `static/css/<machine name>.css` along
its `base` chain, versioned by the file's content hash, and the new
`theme_asset(path=…)` Tera function versions any theme static file the same
way, so a theme file changed by a deploy is fetched afresh. `theme.css` now
carries the kernel version as `base.css` does. A single site install with no
saved settings looks the same: its sheet declares the values `base.css`
already holds as defaults, and nothing in `base.css` reads them yet.
