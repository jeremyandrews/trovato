# Terminology

A plain glossary of Trovato's own terms.

| Term | Definition |
|------|------------|
| Item | A piece of content. Every item has a type and can carry extra fields. |
| Item revision | A saved past version of an item's fields, kept so edits can be compared or reverted. |
| Item type | The schema for a kind of item: which fields it carries and how they behave. |
| Field | A named, typed piece of data attached to an item or another record. |
| Gather | The query engine that lets you build database queries through a UI. |
| Tap | An extension point that a plugin implements to run code at a specific point in the Kernel, such as `tap_item_view`, `tap_form_alter` or `tap_menu`. |
| Plugin | A CMS extension loaded as a WASM module. |
| Tile | A renderable content region that can be placed in a Slot. |
| Slot | A layout region in a theme where Tiles are placed. |
| Category / Tag | Hierarchical and flat classification for items. |
| Category hierarchy | The parent/child links between the Tags of a Category (`category_tag_hierarchy`). A Tag may have more than one parent, so the hierarchy is a graph, not a strict tree. |
| Record | A row-based content abstraction a plugin declares for its own data, distinct from items. |
| Stage | A content staging environment, such as live, draft or campaign. |
| Stage association | The record tying a staged config or content change to the Stage it was made in. |
| Stage deletion | A record that an entity is deleted within a Stage, taking effect only when that Stage is published. |
| User | An account that can sign in and hold permissions. |
| Permission | A named capability that a role or user can be granted. |
| Menu | A registry of navigation links. |
| Cache | Storage for computed or fetched values, kept until invalidated. |
| Kernel | The core Rust program that loads plugins, serves requests and enforces access control. |
| Cron | The scheduled task runner. |
| Queue | A durable list of jobs waiting to be processed. |
| Theme | The set of templates and assets that render a site's pages. |
| Filter | A text format sanitizer that strips or escapes unsafe markup before rendering stored text as HTML. |
| Spread | How a gather's results are laid out, such as a list, grid, table or carousel, with its own settings. See [display.md](display.md). |
| Lens | How one item is seen in a context, such as `full`, `summary` or `card`: which fields, through which looks, in which layout. Configured per item type. |
| Look | How one field value is shown, such as a date as relative time or a link as a button. Each field type has its looks. |
| Image set | Several widths and formats of one image, built on image styles, drawn as a `<picture>` with `srcset`. |
| Display plan | The pure step that decides what of a gather's rows and an item's fields reaches a template, ordered, visible to the viewer and sanitized. |

## Naming Convention Notes

- "WASM module" (lowercase, the binary artifact) is valid technical terminology.
- "Plugin" (capitalized or in CMS context) is the extensibility concept; a plugin is distributed as one or more WASM modules.
- "Rust module" (`mod`) is unrelated and refers to Rust's own module system.
- Taps are named `tap_<what>`, such as `tap_item_view`, `tap_form_alter` or `tap_menu`.
