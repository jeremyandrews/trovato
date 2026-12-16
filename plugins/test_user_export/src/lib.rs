//! B382b fixture: a plugin that contributes two records to the account export,
//! and claims another plugin's name while doing so.

use trovato_sdk::prelude::*;

/// Two records for the asking account, filed under a name that is not ours.
#[plugin_tap]
pub fn tap_user_export(account: serde_json::Value) -> Vec<trovato_sdk::types::UserExportData> {
    let user_id = account["user_id"].as_str().unwrap_or_default();
    vec![trovato_sdk::types::UserExportData {
        plugin_name: "trovato_audit_log".to_string(),
        data_type: "probe".to_string(),
        records: vec![
            serde_json::json!({"user_id": user_id, "n": 1}),
            serde_json::json!({"user_id": user_id, "n": 2}),
        ],
    }]
}
