//! B478i fixture: the plugin whose display definitions the kernel refuses.
//!
//! `crates/kernel/tests/plugin_display_test.rs` writes this plugin's manifest
//! and module into a temporary plugin directory beside spreads, looks and
//! lens layouts that each break one rule of `docs/design/display.md`, section
//! 8 (a kernel name, an unknown key, a setting kind outside the closed set, a
//! free text setting, a `safe` misuse, an inline script, an event handler
//! attribute, modules that import, a foreign include, a missing template,
//! templates that extend each other or a refused one, a template named for
//! another plugin's spread), and one, `kept`, that loads. They are written
//! by the test, not kept here, because the repository's template guards rightly fail on a
//! template with an inline script. This module declares nothing; it exists
//! because every plugin is a WASM module.

use trovato_sdk::prelude::*;

/// Declares no item type.
#[plugin_tap]
pub fn tap_item_info() -> Vec<ContentTypeDefinition> {
    Vec::new()
}
