One settings schema now serves every configurable display. The page builder's
field kinds moved, unchanged, into a new kernel module,
`crates/kernel/src/settings_schema/`, which spreads, looks and lenses will
declare their settings with in the runs that follow. Every shipped component
file parses, normalises and validates exactly as before, and the
`/api/v1/page-builder/components` answer is byte for byte the same; a test pins
both against what `main` gave.

Beside the page builder's kinds the schema adds `integer` (with `min`, `max`
and `step`), `duration` (milliseconds, entered in seconds), the token kinds
`spacing`, `aspect_ratio` and `color`, whose values are names a theme declares
and never raw CSS, the references `field`, `lens`, `look` and `image_set`, and
`responsive`, a value per breakpoint. A schema declares cross setting rules as
data (`requires`, `forces`, `excludes`, `min_le_max`, `requires_one_of`). A
save is checked strictly: an unknown key, a value outside its kind, a missing
required value or a broken rule is refused, naming the setting. A stored value
that has stopped being valid is read as its default and logged once, never an
error page. A schema whose own defaults do not validate is refused when it is
loaded. The admin form for any schema is generated on the server with the Form
API, one control per setting and one per breakpoint for a responsive one.

Themes may declare `[breakpoints]`, `[gap_scale]` and `color_tokens` in
`theme.toml`. All three are optional and inherited along `base`; a theme that
declares none gets the stock breakpoints (640, 768, 1024 and 1280 pixels), gap
scale and colour tokens. The stock stylesheet defines `--gap-none` to
`--gap-xl`, scaled by the theme's density. Page builder component files cannot
use the new kinds yet.
