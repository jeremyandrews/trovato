//! Tools: one definition, one invoker, one audit (B419a).
//!
//! A [`Tool`] is one named operation, declared once with its schemas, effect
//! and permission. The [`Registry`] holds every tool, [`invoke()`] is the only
//! code that runs one, and every invocation leaves a `tool_invocation` row
//! ([`audit`]). The surfaces (the JSON API at `/api/v1/tools`, the MCP server)
//! are projections of the registry. The reference is `docs/design/tools.md`.

pub mod audit;
mod builtin;
pub mod content_type_ops;
mod definition;
mod error;
pub mod gather_ops;
pub mod image_style_ops;
mod invoke;
mod item_ops;
pub mod menu_ops;
pub mod oauth_ops;
mod plugin;
mod principal;
pub mod proposals;
mod registry;
pub mod role_ops;
pub mod site_settings_ops;
pub mod surface_allowlist;
pub mod theme_ops;
pub mod tile_ops;
mod translation_ops;
pub mod user_ops;

pub use builtin::is_staged_revision;
pub use definition::{Description, Effect, Tool, ToolContext, ToolDescriptor};
pub use error::ToolError;
pub use invoke::{
    Invoked, catalog, catalog_in, describe_tool, descriptor_of, invoke, invoke_for_conversation,
    invoke_in, user_context,
};
pub use plugin::{PluginTools, ToolRejection};
pub use principal::{Channel, Credential, Mode, Principal};
pub use registry::{Registry, RegistryError, is_valid_tool_name, registry};
