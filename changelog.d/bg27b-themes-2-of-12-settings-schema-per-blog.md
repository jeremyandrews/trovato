Each blog on a hosted install now renders with its own theme. The theme engine
kept one theme for the whole process, read from the default tenant, so every
blog drew whatever the network site had chosen. It now keeps a map from blog to
theme and settings, built from `site_config` at start and rebuilt on every
`Themes` generation bump, and each request picks its blog's entry. A blog's
choice must be among `themes_offered` (when the operator sets it; otherwise
every installed theme), never an `extra_only` theme through that list, or the
blog's own `themes_extra`; otherwise it falls back
to `theme_network_default`, then to the stock theme. A blog with no choice of
its own never inherits the network site's theme or settings, and a render with
no blog in scope (a background task) uses the stock theme. The blog is the one
the request's content is scoped to in `host` mode; a `header` mode page renders
the default tenant's theme. A theme key written through any path rebuilds every
server's map. A single site install sees no change.

`theme.toml` gains `base`, `extra_only`, a font budget and the settings a theme
offers: `[options]`, `[defaults]` and `[[palettes]]`, checked against one kernel
schema in `theme/settings.rs`. A theme can extend another through `base`: its
templates and static files fall back along the chain to stock, and a cycle, a
chain deeper than three or an unknown base refuses the theme with its reason on
the appearance screen. Settings are validated strictly on write and read
leniently, field by field, so one stale value never drops the rest. This part
stores and validates the settings; later parts compile them into a stylesheet.
