//! Theme engine and template rendering.
//!
//! Provides Tera-based template rendering with template suggestion resolution
//! and RenderElement to HTML conversion.

pub mod choice;
pub mod compile;
mod engine;
pub mod registry;
mod render;
pub mod settings;
pub mod sheet;
pub mod tokens;
mod viewer;

pub use engine::{
    ActiveThemes, BrokenTemplate, RenderScope, TemplateParseError, ThemeEngine, current_blog_scope,
    current_render_scope, in_render_scope, render_markdown, scope_request, scope_request_for,
};
pub(crate) use engine::{is_allowed_markdown_class, is_allowed_markdown_id, tera_error_text};
pub use render::RenderTreeConsumer;
pub use viewer::Viewer;
