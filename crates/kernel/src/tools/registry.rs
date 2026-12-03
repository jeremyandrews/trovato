//! The registry: every tool, checked at boot.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use super::definition::{Effect, Tool};

/// Why a tool was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// The name is not `[a-z][a-z0-9_]*` of at most 64 characters.
    #[error("bad tool name {0:?}: must match [a-z][a-z0-9_]* and be at most 64 characters")]
    BadName(String),
    /// A tool of this name is already registered.
    #[error("tool {0:?} is registered twice")]
    Duplicate(String),
    /// A write or destructive tool has no `describe`.
    #[error("tool {0:?} changes things and must have a describe")]
    MissingDescribe(String),
    /// A schema the tool carries does not compile.
    #[error("tool {0:?} has a schema that does not compile")]
    BadSchema(String),
}

/// Longest tool name: Anthropic's rule is `^[a-zA-Z0-9_-]{1,64}$`.
pub const MAX_NAME_LEN: usize = 64;

/// Whether `name` is a valid tool name.
pub fn is_valid_tool_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    name.len() <= MAX_NAME_LEN
        && first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Every tool, by name.
#[derive(Debug, Default, Clone)]
pub struct Registry {
    tools: BTreeMap<String, Tool>,
}

impl Registry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a tool, or say why not.
    ///
    /// # Errors
    ///
    /// A bad name, a duplicate, a write or destructive tool without a
    /// `describe`, or a schema that does not compile.
    pub fn register(&mut self, tool: Tool) -> Result<(), RegistryError> {
        if !is_valid_tool_name(tool.name()) {
            return Err(RegistryError::BadName(tool.name().to_string()));
        }
        if self.tools.contains_key(tool.name()) {
            return Err(RegistryError::Duplicate(tool.name().to_string()));
        }
        if tool.effect() != Effect::Read && !tool.has_describe() {
            return Err(RegistryError::MissingDescribe(tool.name().to_string()));
        }
        if tool.input_validator.is_none() || tool.output_validator.is_none() {
            return Err(RegistryError::BadSchema(tool.name().to_string()));
        }
        self.tools.insert(tool.name().to_string(), tool);
        Ok(())
    }

    /// The tool called `name`.
    pub fn get(&self, name: &str) -> Option<&Tool> {
        self.tools.get(name)
    }

    /// Every tool name, sorted.
    pub fn names(&self) -> Vec<&str> {
        self.tools.keys().map(String::as_str).collect()
    }

    /// Every tool, sorted by name.
    pub fn iter(&self) -> impl Iterator<Item = &Tool> {
        self.tools.values()
    }
}

/// The kernel's registry: built once, on first use, and refused (a panic at
/// boot) if any tool it declares breaks the rules above.
#[allow(clippy::expect_used)]
pub fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = Registry::new();
        super::builtin::register_all(&mut registry)
            .expect("the kernel's tool registry must satisfy the registry rules");
        registry
    })
}
