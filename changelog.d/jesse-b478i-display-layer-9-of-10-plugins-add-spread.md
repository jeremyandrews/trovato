Plugins add spreads, looks, lens presets and lens layouts as data. An enabled
plugin's `spreads/*.spread.toml`, `looks/*.look.toml`,
`lenses/<item_type>.<lens>.toml` and `lens_layouts/<name>.toml` are read at
startup into the registries the kernel's own definitions are in, by the same
readers with `deny_unknown_fields` and the shared settings schema, and drawn
with no plugin call at render time. Their templates are linted at load under
plugin rules (`safe` only on the plan's `row.html`, `field.html` and
`group.html`, includes only of the plugin's own display templates, no inline
script, style or event handler), and what any spread's template writes, the
kernel's included, passes the display sanitiser before it reaches the page. A
spread's stylesheets and one same origin ES module (which imports nothing),
and a look's or layout's
stylesheets, are served from `/static/plugins/<name>/` and attached only on a
page that draws them; the Content Security Policy is unchanged. Settings may
only choose tokens, numbers, flags and declared classes. A definition that
does not load, takes a kernel name, or has a template that pulls itself in
again, is disabled alone with a logged error naming its file, and whatever names it draws with the kernel default. A lens
preset applies to the declaring plugin's own item types until a site builder
saves a configuration, and is never written over one. The worked example is
`plugins/trovato_display_example`.
