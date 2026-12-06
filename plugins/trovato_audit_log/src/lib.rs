//! Audit log plugin for Trovato.
//!
//! Provides audit logging for content, auth, and permission changes.

use trovato_sdk::prelude::*;

#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        "view audit log",
        "View audit log",
    )]
}

#[plugin_tap]
pub fn tap_menu() -> Vec<MenuDefinition> {
    vec![
        MenuDefinition::new("/admin/reports/audit", "Audit Log")
            .permission("view audit log")
            .parent("/admin/reports"),
    ]
}

/// Request the registered account cleanup in the kernel's deletion transaction.
#[plugin_tap]
pub fn tap_user_delete(_account: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"erase_column": "audit_log.entity_id"})
}

/// Export this account's rows of `audit_log` for the account's data archive.
/// Only rows keyed to the asking account are read; at most the newest 500.
#[plugin_tap]
pub fn tap_user_export(account: serde_json::Value) -> Vec<trovato_sdk::types::UserExportData> {
    let Some(user_id) = account.get("user_id").and_then(serde_json::Value::as_str) else {
        return Vec::new();
    };
    let rows = trovato_sdk::host::query_raw(
        "SELECT id, action, entity_type, entity_id, user_id, ip_address, details, created FROM audit_log WHERE user_id = $1::uuid ORDER BY created DESC, id LIMIT 500",
        &[serde_json::json!(user_id)],
    )
    .ok()
    .and_then(|json| serde_json::from_str::<Vec<serde_json::Value>>(&json).ok())
    .unwrap_or_default();
    vec![trovato_sdk::types::UserExportData {
        plugin_name: "trovato_audit_log".to_string(),
        data_type: "audit_log".to_string(),
        records: rows,
    }]
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn perm_returns_one_permission() {
        let perms = __inner_tap_perm();
        assert_eq!(perms.len(), 1);
        assert_eq!(perms[0].name, "view audit log");
    }

    #[test]
    fn menu_returns_one_route() {
        let menus = __inner_tap_menu();
        assert_eq!(menus.len(), 1);
        assert_eq!(menus[0].path, "/admin/reports/audit");
    }
}
