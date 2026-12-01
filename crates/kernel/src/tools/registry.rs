//! Every tool the running kernel knows about (B419a design §1).

use std::sync::{Arc, OnceLock};

use crate::tap::UserContext;
use crate::tools::definition::ToolDef;

/// Why the registry refused to build.
#[derive(Debug, Clone, thiserror::Error)]
pub enum RegistryError {
    /// A tool's name is not `[a-z][a-z0-9_]*`, or is longer than 64
    /// characters.
    #[error(
        "tool name '{0}' is invalid: must match [a-z][a-z0-9_]*, at most 64 characters"
    )]
    InvalidName(String),

    /// Two tools were registered under the same name.
    #[error("tool name '{0}' is registered twice")]
    DuplicateName(String),

    /// A `Write` or `Destructive` tool was registered with no `describe`
    /// handler.
    #[error("tool '{0}' is a write or destructive tool and has no describe handler")]
    MissingDescribe(String),
}

/// Every tool the kernel knows about, built once at boot.
#[derive(Debug)]
pub struct ToolRegistry {
    tools: Vec<Arc<ToolDef>>,
}

impl ToolRegistry {
    /// Start building a registry.
    pub fn builder() -> ToolRegistryBuilder {
        ToolRegistryBuilder::new()
    }

    /// The tool named `name`, if one is registered.
    pub fn get(&self, name: &str) -> Option<&Arc<ToolDef>> {
        self.tools.iter().find(|t| t.name() == name)
    }

    /// Every registered tool, in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<ToolDef>> {
        self.tools.iter()
    }

    /// Every tool `principal` may see: holds the tool's permission. No
    /// per-surface opt-out — a surface filters this and nothing more (design
    /// §1).
    pub fn visible_to(&self, principal: &UserContext) -> Vec<&Arc<ToolDef>> {
        self.tools
            .iter()
            .filter(|t| principal.can(t.permission()))
            .collect()
    }
}

/// Accumulates tools, then validates all of them together.
#[derive(Default)]
pub struct ToolRegistryBuilder {
    tools: Vec<ToolDef>,
}

impl ToolRegistryBuilder {
    /// An empty builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one tool. Validation happens in [`Self::build`], once, for every
    /// tool at once, so the errors name every problem rather than the first.
    #[must_use]
    pub fn register(mut self, def: ToolDef) -> Self {
        self.tools.push(def);
        self
    }

    /// Validate every tool and build the registry, or report the first
    /// problem found: a bad name, a duplicate name, or a `Write` /
    /// `Destructive` tool with no `describe`.
    ///
    /// # Errors
    ///
    /// See [`RegistryError`].
    pub fn build(self) -> Result<ToolRegistry, RegistryError> {
        let mut seen: std::collections::HashSet<&'static str> = std::collections::HashSet::new();
        for def in &self.tools {
            if !is_valid_name(def.name()) {
                return Err(RegistryError::InvalidName(def.name().to_string()));
            }
            if !seen.insert(def.name()) {
                return Err(RegistryError::DuplicateName(def.name().to_string()));
            }
            if matches!(
                def.effect(),
                crate::tools::Effect::Write | crate::tools::Effect::Destructive
            ) && !def.has_describe()
            {
                return Err(RegistryError::MissingDescribe(def.name().to_string()));
            }
        }
        Ok(ToolRegistry {
            tools: self.tools.into_iter().map(Arc::new).collect(),
        })
    }
}

/// `[a-z][a-z0-9_]*`, at most 64 characters (design §1).
fn is_valid_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 64 {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The one registry the running kernel builds at boot: the tools
/// `crate::tools::ops::all()` registers.
///
/// # Panics
///
/// If any tool fails to validate — the same refusal [`ToolRegistryBuilder::build`]
/// returns, turned into a boot-time panic, because a kernel that cannot form
/// a valid registry cannot safely serve any surface that reads one.
#[allow(clippy::expect_used)]
pub fn registry() -> &'static ToolRegistry {
    static REGISTRY: OnceLock<ToolRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        crate::tools::ops::all()
            .into_iter()
            .fold(ToolRegistryBuilder::new(), ToolRegistryBuilder::register)
            .build()
            .expect("the kernel's own tool registrations must be valid")
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn valid_names() {
        for name in ["item_list", "a", "category_list_tags", "x1_2"] {
            assert!(is_valid_name(name), "{name}");
        }
    }

    #[test]
    fn invalid_names() {
        for name in [
            "",
            "Item",
            "item-list",
            "1item",
            "_item",
            "item.list",
            &"a".repeat(65),
        ] {
            assert!(!is_valid_name(name), "{name}");
        }
    }

    #[test]
    fn the_real_registry_builds() {
        // Boots the static registry once; a panic here is the "refuses at
        // boot" contract firing on the kernel's own tools.
        assert!(registry().iter().count() >= 10);
    }
}
