# Page builder

The page builder lets an editor compose a page from sections (a hero, text
blocks, calls to action, columns and more) in a visual editor. The
`trovato_page_builder` plugin is enabled on a fresh install and provides the
**Landing page** content type.

## Composing a Landing page

Select **Landing page** on the add content screen. Enter a title and compose
the required **Page layout** from components such as Hero, Text block and Call
to action, then save. The published page shows the layout without a field
label.

## The canvas

The editor's canvas shows the page as a visitor will see it. It is a frame
that links the stylesheets the item's published page links: the shared
`base.css`, the theme's sheets along its `base` chain (or the stock theme's
`theme.css`), the site's compiled sheet, `/static/css/page-builder.css`, and
each sheet a component or a gather's spread on the page declares. The kernel
lists the first four with the same function the stock `base.html` links them
with (`site_stylesheets()`; the widget's `data-canvas-stylesheets` attribute
holds `canvas_stylesheets()`), so for a theme that keeps that template the list
cannot drift from the page. A theme that replaces `base.html` and links sheets
of its own is not followed: the canvas still links the theme's chain sheets,
not what its template writes. The components' sheets follow the components on
the canvas, in page order; one removed takes its sheets with it.

Every component in the canvas, the standard set's and every plugin's, is drawn
by the kernel through `POST /api/v1/page-builder/preview`, with the page's own
template, normalization and sanitizer: a Text block shows its Markdown
rendered. There is no second, React copy of any template to keep in step, and
a plugin component needs no editor code at all. The editor waits 300 ms after
a change, sends one request holding every component that changed, and keeps
each answer, so a component that did not change is not asked for again. Links
and other controls inside a component do nothing in the canvas: a click
selects the component.

The preview takes `{ "component": {...} }`, answered `{ html, stylesheets,
scripts, errors }`, or `{ "components": [...] }`, at most 50, answered
`{ "results": [...] }` in the same order. It needs **use page builder**: anyone
else gets a refusal and no HTML. One component is drawn whole, its zones'
children included, as it always was. In a batch, which is what the editor
sends, a component's zones are drawn as empty `pb-zone-slot` divs, where the
editor mounts its drop zones, and each child is previewed on its own; each
batched component's references are resolved as they would be were it sent
alone.

## When a component cannot be shown

A component whose template fails, whose template is missing, or which fails
the accessibility checks (an image without alt text, a level 1 heading on a component that may not hold one) hides
only itself, on the published page, in the canvas and anywhere else the layout
renders. The rest of the page, its zone siblings included, renders as usual.

A visitor sees nothing in its place. Someone with **use page builder** sees a
note there, "The Call to Action component could not be shown.", in the canvas
and on the published page alike, so the fault is found where it is. The kernel
logs the failure once per render with the component type, and the item id
when the item page renders it. In the canvas, the note sits beside the
component's validation errors, which say what to fix.

## Live blocks

Some components a plugin adds are live: a number of seats left, today's price,
a signup form. Add one, move it and fill in its settings like any other
component. What it shows comes from the plugin each time somebody opens the
page, so it is up to date without editing the page again. The canvas shows what
it says now, and a form in it is drawn switched off there: it works on the
published page. A visitor who sends such a form with a mistake in it gets the
same page back, with the mistake named and what they typed still there.

A live block that has nothing to show leaves no gap on the page; the canvas
says "This block shows nothing right now." One that fails hides only itself, as
described above. A page may hold up to 20. A page with a live block is not kept
by the page cache or a CDN, so it costs the site a little more on every visit
than an ordinary page: put one where it earns its place. See
[plugin-development.md](plugin-development.md#live-blocks) to write one.

## The page heading, anchors and alt text

A page's title is its one `<h1>`. When the **Hero** is the real heading, set
its heading level to 1: the item page then leaves out its own title heading, so
the page still has exactly one. Only the Hero may be level 1, and only one
component per page; saving a second is refused with an error on its heading
level, and a stored page that holds two shows only the first.

The ids a component writes (an accordion's panels, an anchor a link points at)
are kept with the prefix `pb-`, and the links, `aria-controls` and
`aria-labelledby` that name them are rewritten to match. From another page, link
to `#pb-<id>`.

An image needs alt text, except one its component declares decorative: the
Quote's avatar sits beside the speaker's name, so it saves without alt text and
is drawn with an empty one. See
[plugin-development.md](plugin-development.md#ids-and-anchors) for how a
component declares these.

## Items and listings on a page

A **Card Grid** card may name an item, drawn through the lens the grid picks,
and the grid may list a gather's rows, drawn through the gather's spread. Both
are drawn by the kernel exactly as on their own pages, for the viewer reading
the page: an item or a gather the viewer may not see is left out. So a map
listing draws its map with a pin for each place and a "Show on map" button
on each card, a gallery opens its pictures large over the page, and a lens
whose pictures open in a lightbox does so in a card. The page links the
stylesheets and modules each listing and lens needs, in the canvas as well.

This markup is the kernel's own and reaches the page as drawn, in a zone of
another component too. Everything an editor types and everything a
component's template writes is cleaned as it always was, so no script, event
handler, `style`, button or `data-` attribute of theirs reaches the page; a
listing's buttons and `data-` attributes are kept only because the kernel
drew them.
The ids inside a listing carry the `pb-` prefix; the same listing placed
twice on one page gets `pb-2-` the second time, so no id is given twice. A
listing shows at most the rows its component allows and no pager, and its
headings start at level 2.

## Colours from the theme

The components' sheet, `static/css/page-builder.css`, names each of its
colours as a custom property with a fixed default, listed at its head. A
theme that sets them on `:root` gives every component its own palette, light
and dark: Manuale sets them from the palette the owner chose. A theme that
sets none shows the defaults.

## A layout on another content type

Open the content type's field list and choose **Page layout (page builder)**
in the add field form. The choice is offered while the plugin is enabled; a
page builder field added earlier keeps working when the plugin is disabled.

## Who may edit a layout

Changing a layout takes the **use page builder** permission, granted on the
People permissions screen. The kernel checks it on the item form, the
component list the editor loads and every write (the item form, tools and
imports alike), whether or not the plugin is enabled. Editing the item also
takes the ordinary edit permission.

An editor who may edit the item but not its layout sees the layout as a read
only box ("You do not have permission to edit this layout.") and can still
change the title and other fields: the stored layout is kept. A tool write
that changes the layout without the permission is refused with an error on the
field; one that leaves the layout out, or sends it unchanged, keeps it.

To let an author create, edit and publish their own Landing pages, grant
**create landing_page content**, **edit own landing_page**, **use page
builder** and **publish content**.

## Upgrading

A site that recorded the plugin as disabled keeps it disabled. The upgrade
grants **use page builder** once to every role that could already create or
edit content, so no role loses a layout it could edit before; see
[UPGRADING.md](../UPGRADING.md#page-builder-access).
