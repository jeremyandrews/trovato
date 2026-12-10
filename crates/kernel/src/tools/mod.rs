//! Tools: one definition, one invoker, one audit (B419a).
//!
//! A [`Tool`] is one named operation, declared once with its schemas, effect
//! and permission. The [`Registry`] holds every tool, [`invoke()`] is the only
//! code that runs one, and every invocation leaves a `tool_invocation` row
//! ([`audit`]). The surfaces (the JSON API at `/api/v1/tools`, the MCP server)
//! are projections of the registry. The reference is `docs/design/tools.md`.

pub mod audit;
mod builtin;
mod definition;
mod error;
mod invoke;
mod principal;
pub mod proposals;
mod registry;
pub mod surface_allowlist;

pub use definition::{Description, Effect, Tool, ToolContext, ToolDescriptor};
pub use error::ToolError;
pub use invoke::{Invoked, catalog, catalog_in, describe_tool, invoke, invoke_in, user_context};
pub use principal::{Channel, Credential, Mode, Principal};
pub use registry::{Registry, RegistryError, is_valid_tool_name, registry};
