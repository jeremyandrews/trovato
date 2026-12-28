//! The display layer: lenses, looks and the display plan
//! (`docs/design/display.md`).
//!
//! A **lens** is how one item is seen in a context; the item page draws an
//! item through `full`. A **look** is how one field value is drawn. Between
//! the item and the template sits one pure function, [`plan_display`], which
//! decides what reaches the template: the fields in the lens's order, each
//! with its look, label and values, only the fields the viewer may see,
//! nested references bounded by one depth and cycle budget. Tera only draws
//! the tree it returns.
//!
//! The steps, for the item page:
//!
//! 1. `load::render` loads what the plan reads ([`plan::DisplayInput`]):
//!    the lens configuration ([`store`]), the files, referenced items and
//!    aliases the fields name, and the page builder fields' output, every
//!    referenced item access checked before it is kept;
//! 2. [`plan_display`] plans the [`tree::DisplayTree`], with no database,
//!    cache, Tera, plugin or clock;
//! 3. [`draw`] fills each field's and group's markup through its look;
//! 4. the route renders `lens/full--<type>--<id>.html`, `lens/full--<type>.html`
//!    or `lens/full.html`, a theme's `elements/item*` override still taking
//!    precedence at each level ([`item_template_suggestions`]).
//!
//! **`tap_item_view` is not part of any of it.** The item page dispatches
//! it once, before loading, as it always has; the plan never dispatches a
//! tap, and no spread or nested lens ever causes one. Its string output is
//! cleaned by [`plugin_output::sanitize`] before any template sees it.
//!
//! Listings draw each row through a lens the same way, in batches
//! ([`listing`]): the front page's promoted list and the blog listing
//! through `summary` (or the shape the theme's `post_list` asks for), feeds
//! through `feed`, search results through `search_result`.
//!
//! Display templates are checked by [`lint`] when they load: `safe` only on
//! the tree's `html` and the sanitised `plugin_output`. A spread's drawn
//! markup, and a plugin look's or layout's, passes the display policy as
//! well ([`walls`]).
//!
//! Plugins add spreads, looks, lens presets and lens layouts as data, read
//! at startup into the same registries ([`plugin_defs`]); nothing a plugin
//! adds runs at render time.

pub mod behaviour;
pub mod brief;
pub mod cell_width;
pub mod columns;
pub mod draw;
pub mod format;
pub mod lens;
pub(crate) mod link_targets;
pub mod lint;
pub mod listing;
pub mod load;
pub mod log;
pub mod looks;
pub mod map;
pub mod maps;
pub mod plan;
pub mod plugin_defs;
pub mod plugin_output;
pub mod post_list;
pub mod prepare;
pub mod route;
pub mod spread;
pub mod spread_plan;
pub mod spread_render;
pub mod store;
pub mod tree;
pub mod walls;

pub use plan::{DisplayInput, FieldVisibility, plan_display};
pub use tree::DisplayTree;

/// The templates the item page tries for an item of `item_type` with `id`,
/// most specific first. At each level a theme's `elements/item*` override,
/// the item page's template before lenses, comes before the stock lens
/// template, so no theme that overrides the item template breaks; the
/// kernel itself ships only the `lens/full*` templates.
pub fn item_template_suggestions(item_type: &str, id: uuid::Uuid) -> Vec<String> {
    vec![
        format!("elements/item--{item_type}--{id}"),
        format!("lens/{}--{item_type}--{id}", lens::FULL),
        format!("elements/item--{item_type}"),
        format!("lens/{}--{item_type}", lens::FULL),
        "elements/item".to_string(),
        format!("lens/{}", lens::FULL),
    ]
}

#[cfg(test)]
mod catalogue_tests;
#[cfg(test)]
mod tests;
