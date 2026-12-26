//! Theme engine and template rendering.
//!
//! Provides Tera-based template rendering with template suggestion resolution
//! and RenderElement to HTML conversion.

pub mod accent;
pub mod asset_version;
pub mod choice;
pub mod colour;
pub mod colour_name;
pub mod compile;
pub mod default_tiles;
pub mod derive;
mod engine;
pub mod page_layout;
pub mod palette;
pub mod regions;
pub mod registry;
mod render;
pub mod settings;
pub mod sheet;
pub mod site_theme;
pub mod tokens;
pub mod uploads;
pub mod venue;
mod viewer;
pub mod webfont;

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod bolina_tests;
#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod cronaca_tests;
#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod fonts_tests;
#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod manuale_tests;
#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod menus_tests;
#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod pietra_tests;
#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod trovato_rs_tests;

pub use engine::{
    ActiveThemes, BrokenTemplate, RenderScope, TemplateParseError, ThemeEngine,
    current_render_scope, current_site_scope, in_preview, in_render_scope, render_markdown,
    scope_request, scope_request_for,
};
pub(crate) use engine::{
    format_date_localized, format_date_time_localized, is_allowed_markdown_class,
    is_allowed_markdown_id, is_language_name, localized_month_name, tera_error_text,
};
pub use render::RenderTreeConsumer;
pub use viewer::Viewer;
