//! The kernel's tool registry and invoker (B419a).
//!
//! See `docs/design/tools.md` for the whole design. In brief: a **tool** is
//! one named operation, declared once here with its schemas, its effect and
//! its permission ([`ToolDef`]); the **registry** ([`ToolRegistry`],
//! [`registry`]) holds every tool the kernel knows about; the **invoker**
//! ([`invoke`]) is the only code that runs a tool's handler, and every
//! surface — the JSON API (`routes::tools_api`), MCP
//! (`trovato_mcp::server`), and later the Assistant, the in site AI and the
//! HTML forms — reaches a tool through it.

pub mod audit;
mod definition;
mod error;
mod invoke;
mod ops;
mod registry;

pub use definition::{Channel, Description, Effect, ToolContext, ToolDef, ToolDefBuilder};
pub use error::ToolError;
pub use invoke::{InvokeMode, InvokeOutcome, invoke};
pub use registry::{RegistryError, ToolRegistry, ToolRegistryBuilder, registry};
