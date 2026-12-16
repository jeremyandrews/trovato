//! External identity provider configuration.
use serde_json::{Value, json};
use trovato_sdk::types::UserExportData;
use trovato_sdk::{escape_html, host, plugin_tap_result, prelude::*};

const PATH: &str = "/admin/config/external-login";
const PERMISSION: &str = "administer external login";
const FIELDS: &[(&str, &str)] = &[
    ("label", "Provider label"),
    ("kind", "Protocol (oidc or oauth2)"),
    ("issuer", "OpenID issuer"),
    ("authorize_url", "Authorization URL"),
    ("token_url", "Token URL"),
    ("userinfo_url", "Userinfo URL"),
    ("client_id", "Client ID"),
    ("secret_env", "Client secret environment variable"),
    ("scopes", "Scopes"),
    ("subject_claim", "Subject claim"),
    ("name_claim", "Name claim"),
    ("email_claim", "Email claim"),
    ("verified_claim", "Verified email claim"),
    ("button", "Button text"),
    ("icon", "Button icon (text)"),
];

/// Grant access to provider credentials and identity policy.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        PERMISSION,
        "Configure external login providers",
    )]
}

/// Export the external identities linked to this account: which provider, issuer
/// and subject. The stored refresh token is credential material and is left out.
/// A failed read fails the export of this plugin's data, so the archive names it
/// under `plugin_errors` instead of showing an empty set.
#[plugin_tap_result]
pub fn tap_user_export(account: Value) -> Result<Vec<UserExportData>, String> {
    const PAGE: usize = 500;
    let Some(user_id) = account.get("user_id").and_then(Value::as_str) else {
        return Ok(Vec::new());
    };
    let mut records: Vec<Value> = Vec::new();
    loop {
        let json = host::query_raw(
            "SELECT id, provider, issuer, subject FROM external_identity WHERE user_id = $1::uuid ORDER BY provider, issuer, subject LIMIT 500 OFFSET $2::bigint",
            &[json!(user_id), json!(records.len())],
        )
        .map_err(|code| format!("query failed: {code}"))?;
        let page: Vec<Value> =
            serde_json::from_str(&json).map_err(|e| format!("unreadable rows: {e}"))?;
        let full = page.len() == PAGE;
        records.extend(page);
        if !full {
            break;
        }
    }
    Ok(vec![UserExportData {
        plugin_name: "trovato_oidc_login".to_string(),
        data_type: "external_identity".to_string(),
        records,
    }])
}

/// Provider configuration pages.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::route("GET", PATH, "index")
            .title("External login")
            .permission(PERMISSION),
        MenuRoute::route("GET", "/admin/config/external-login/:provider", "edit")
            .permission(PERMISSION),
        MenuRoute::route("POST", "/admin/config/external-login/:provider", "save")
            .permission(PERMISSION),
    ]
}

// The namespaced provider key must fit site_config.key (64 characters).
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 29
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn settings_form(config: &Value) -> Value {
    let mut elements = json!({});
    for (weight, (key, title)) in FIELDS.iter().enumerate() {
        elements[key] = json!({"type":"textfield","title":title,"default_value":config[key].as_str().unwrap_or_default(),"weight":weight});
    }
    elements["kind"]["type"] = json!("select");
    elements["kind"]["options"] = json!([
        ["oidc", "OpenID Connect"],
        ["oauth2", "OAuth2 with userinfo mapping"]
    ]);
    elements["kind"]["title"] = json!("Protocol");
    for (key, title) in [
        ("enabled", "Enable provider"),
        ("store_refresh", "Save encrypted refresh tokens"),
        ("trusted_email", "Trust verified email for account linking"),
    ] {
        elements[key] = json!({"type":"checkbox","title":title,"default_value":config[key].as_bool().unwrap_or(false),"weight":20});
    }
    elements["save"] = json!({"type":"submit","value":"Save provider","weight":30});
    json!({"form_id":"trovato_oidc_login_provider","elements":elements})
}

/// Present provider presets and save validated configuration through the form pipeline.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    let Ok(presets) =
        serde_json::from_str::<serde_json::Map<String, Value>>(include_str!("../presets.json"))
    else {
        return ApiResponse::error(500, "Provider presets unavailable");
    };
    if request.callback == "index" {
        let mut html = String::from("<ul>");
        for (key, preset) in &presets {
            let label = escape_html(preset["label"].as_str().unwrap_or(key));
            html.push_str(&format!("<li><a href=\"{PATH}/{key}\">{label}</a></li>"));
        }
        html.push_str(&format!(
            "<li><a href=\"{PATH}/custom\">Custom provider</a></li></ul>"
        ));
        return ApiResponse::themed("External login", html);
    }
    let Some(key) = request.params.get("provider").filter(|key| valid_key(key)) else {
        return ApiResponse::error(400, "Invalid provider identifier");
    };
    let variable = format!("provider_{key}");
    let Ok(raw) = host::variables_get(&variable, "") else {
        return ApiResponse::error(500, "Provider settings unavailable");
    };
    let config = if raw.is_empty() {
        presets
            .get(key)
            .cloned()
            .unwrap_or_else(|| json!({"kind":"oidc","scopes":"openid profile email"}))
    } else {
        match serde_json::from_str(&raw) {
            Ok(config) => config,
            Err(_) => return ApiResponse::error(500, "Invalid stored settings"),
        }
    };
    if request.callback == "edit" {
        return ApiResponse::themed("External login provider", "")
            .with_form(settings_form(&config));
    }
    let Some(values) = request.form_values.filter(|_| request.callback == "save") else {
        return ApiResponse::error(400, "Submit the provider form");
    };
    let mut saved = json!({});
    for (field, _) in FIELDS {
        saved[field] = json!(
            values
                .get(*field)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
        );
    }
    for field in ["enabled", "trusted_email", "store_refresh"] {
        saved[field] = json!(values.get(field).and_then(Value::as_str) == Some("1"));
    }
    let secret = saved["secret_env"].as_str().unwrap_or_default();
    let valid_reference = secret.starts_with("TROVATO_OIDC_")
        && secret
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    if !(secret.is_empty() || valid_reference) {
        return ApiResponse::error(400, "Use a TROVATO_OIDC_ environment variable name");
    }
    if !matches!(saved["kind"].as_str(), Some("oidc" | "oauth2")) {
        return ApiResponse::error(400, "Choose oidc or oauth2");
    }
    if host::variables_set(&variable, &saved.to_string()).is_err() {
        return ApiResponse::error(500, "Provider settings could not be saved");
    }
    ApiResponse::themed("External login provider", "<p>Provider saved.</p>")
        .with_form(settings_form(&saved))
}

#[cfg(test)]
// Fail at the preset that could not be decoded.
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    #[test]
    fn gitlab_uses_an_editable_issuer_and_starts_untrusted() {
        let presets: Value =
            serde_json::from_str(include_str!("../presets.json")).expect("valid presets");
        let form = settings_form(&presets["gitlab"]);
        assert_eq!(form["form_id"], "trovato_oidc_login_provider");
        let fields = &form["elements"];
        assert_eq!(fields["issuer"]["default_value"], "https://gitlab.com");
        assert_eq!(fields["kind"]["default_value"], "oidc");
        assert_eq!(fields["scopes"]["default_value"], "openid profile email");
        assert_eq!(fields["trusted_email"]["default_value"], false);
        assert_eq!(fields["enabled"]["default_value"], false);
    }
}
