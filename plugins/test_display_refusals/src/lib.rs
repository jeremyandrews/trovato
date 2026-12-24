//! B478i fixture: display definitions the kernel must refuse at startup.
//!
//! The spreads, looks and lens layouts in this plugin's directories each
//! break one rule of `docs/design/display.md`, section 8 (a kernel name, an
//! unknown key, a setting kind outside the closed set, a free text setting,
//! a `safe` misuse, an inline script, an event handler attribute, a module
//! from another origin), beside one, `kept`, that loads. The test checks each
//! is refused with its reason and that pages still render. This module
//! declares nothing; it exists because every plugin is a WASM module.

use trovato_sdk::prelude::*;

/// Declares no item type.
#[plugin_tap]
pub fn tap_item_info() -> Vec<ContentTypeDefinition> {
    Vec::new()
}
