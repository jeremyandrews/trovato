The page builder canvas draws every component through the kernel, with the page's own templates, so a Text block shows its Markdown rendered and there is no second React copy of the standard components to keep in step ([#557](https://github.com/jeremyandrews/trovato/pull/557)).

The canvas is a frame linking the sheets the item's public page links (`base.css`, the theme's sheets, the blog's compiled sheet, the components' and spreads' own), listed by the kernel with the function `base.html` uses ([#557](https://github.com/jeremyandrews/trovato/pull/557)).

`POST /api/v1/page-builder/preview` also takes `{ "components": [...] }`, at most 50, answered in order; the editor waits 300 ms after a change and sends one batch of what changed, keeping each answer ([#557](https://github.com/jeremyandrews/trovato/pull/557)).

A component whose template fails, is missing or fails the accessibility checks hides only itself on every surface: a visitor sees the rest of the page, an editor sees a note naming the component ([#557](https://github.com/jeremyandrews/trovato/pull/557)).

The editor's accessibility faults left by B537 are fixed: a link inside a selectable canvas component, the unlabelled Markdown field, the loading spinner's label, the drawer headings' contrast and the empty outline's list ([#557](https://github.com/jeremyandrews/trovato/pull/557)).
