//! BG54a test fixture: a plugin whose own table, `bg54_note`, is declared per
//! blog in its manifest's `blog_tables`.
//!
//! `plugin_blog_tables_test` drives the kernel's `db` host functions under
//! this plugin's manifest and runs its migration through the real plugin
//! migration runner; the one export below only keeps the module importing
//! the interface its manifest declares.

/// Count the notes the current request may see, through the structured
/// `select` the kernel filters by blog. Returns the count, or the host's
/// error code.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn count_notes() -> i64 {
    match trovato_sdk::host::db::select(&serde_json::json!({ "table": "bg54_note" })) {
        Ok(rows) => i64::try_from(rows.len()).unwrap_or(i64::MAX),
        Err(code) => i64::from(code),
    }
}
