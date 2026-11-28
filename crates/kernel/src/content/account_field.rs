//! Account fields (B292): fields on every user account, reusing the item
//! field system (`FieldDefinition`/`FieldType`) rather than a second one.
//!
//! There is exactly one set of account fields, held in the singleton row
//! `account_field_settings` (id 1) and cached process-wide the same way
//! `content::text_format` caches the stored text formats: a write replaces
//! the table row, reloads this process's copy and bumps
//! `CacheKind::ProfileFields` so every other server reloads too. Writes are
//! an admin action, rare enough that this is a plain `RwLock`, not the
//! moka-backed, multi-writer-safe cache `ContentTypeRegistry` needs for
//! content types declared by many plugins at every boot.
//!
//! The values an account's fields hold are stored in the existing
//! `users.data` column, under a `fields` key (`User::account_field_values`,
//! `User::set_account_fields`), beside the ad hoc keys already stored there
//! (`pending_email`, `pending_approval`) — no new column, so no rewrite of
//! an existing site's `users` table.

use std::sync::{Arc, LazyLock, RwLock};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use trovato_sdk::types::FieldDefinition;

use super::field_bundle::{self, AddFieldError};

/// The `item_type` string this bundle's `tap_field_access` dispatches and
/// field-access cache entries are keyed under — see
/// `content::profile_access`.
pub const ITEM_TYPE_KEY: &str = "account";

/// The config entity id of the one `account_field_settings` row: it is a
/// singleton, so there is no machine name to carry one.
pub const CONFIG_ID: &str = "account";

/// Account fields, as a config entity (`config_storage::ConfigEntity`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountFieldSettings {
    pub fields: Vec<FieldDefinition>,
}

/// The account fields, as a config entity.
pub async fn load_settings(pool: &PgPool) -> Result<AccountFieldSettings> {
    Ok(AccountFieldSettings {
        fields: load(pool).await?,
    })
}

/// Save the account fields from a config entity.
pub async fn save_settings(pool: &PgPool, settings: &AccountFieldSettings) -> Result<()> {
    persist(pool, &settings.fields).await?;
    changed(pool).await;
    Ok(())
}

static REGISTRY: LazyLock<RwLock<Arc<Vec<FieldDefinition>>>> =
    LazyLock::new(|| RwLock::new(Arc::new(Vec::new())));

/// Every account field, in declared order.
pub fn all() -> Arc<Vec<FieldDefinition>> {
    match REGISTRY.read() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

/// One account field by machine name.
pub fn get(field_name: &str) -> Option<FieldDefinition> {
    all().iter().find(|f| f.field_name == field_name).cloned()
}

fn replace(fields: Vec<FieldDefinition>) {
    let fields = Arc::new(fields);
    match REGISTRY.write() {
        Ok(mut guard) => *guard = fields,
        Err(poisoned) => *poisoned.into_inner() = fields,
    }
}

/// Load the stored account fields into the registry.
pub async fn reload(pool: &PgPool) -> Result<()> {
    replace(load(pool).await?);
    Ok(())
}

fn parse_fields(settings: Option<&serde_json::Value>) -> Vec<FieldDefinition> {
    let Some(raw) = settings.and_then(|s| s.get("fields")) else {
        return Vec::new();
    };
    match serde_json::from_value(raw.clone()) {
        Ok(fields) => fields,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "failed to parse account_field_settings.settings.fields; reading as having no fields"
            );
            Vec::new()
        }
    }
}

async fn load(pool: &PgPool) -> Result<Vec<FieldDefinition>> {
    let settings: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT settings FROM account_field_settings WHERE id = 1")
            .fetch_optional(pool)
            .await
            .context("failed to load account field settings")?;
    Ok(parse_fields(settings.as_ref()))
}

async fn persist(pool: &PgPool, fields: &[FieldDefinition]) -> Result<()> {
    let settings =
        serde_json::json!({ "fields": serde_json::to_value(fields).context("serialize fields")? });
    sqlx::query(
        "INSERT INTO account_field_settings (id, settings) VALUES (1, $1) \
         ON CONFLICT (id) DO UPDATE SET settings = EXCLUDED.settings, changed = NOW()",
    )
    .bind(settings)
    .execute(pool)
    .await
    .context("failed to save account field settings")?;
    Ok(())
}

/// Reload this process's copy and tell every other server to reload theirs.
/// Call after a write commits.
async fn changed(pool: &PgPool) {
    if let Err(e) = reload(pool).await {
        tracing::warn!(error = %e, "failed to reload account fields after a change");
    }
    crate::cache::generation::bump(crate::cache::generation::CacheKind::ProfileFields);
}

/// Add a field, through [`field_bundle::add_field`].
pub async fn add_field(
    pool: &PgPool,
    field_name: &str,
    field_label: &str,
    field_type: &str,
    category: Option<&str>,
) -> Result<(), AddFieldError> {
    let mut fields = load(pool).await?;
    let category = match field_bundle::parse_field_type(field_type) {
        Some(trovato_sdk::types::FieldType::CategoryReference(_)) => Some(
            field_bundle::existing_category(
                pool,
                category.ok_or(AddFieldError::CategoryRequired)?,
            )
            .await?,
        ),
        _ => None,
    };
    field_bundle::add_field(&mut fields, field_name, field_label, field_type, category)?;
    persist(pool, &fields).await?;
    changed(pool).await;
    Ok(())
}

/// Update a field's label, required flag and cardinality.
pub async fn update_field(
    pool: &PgPool,
    field_name: &str,
    label: &str,
    required: bool,
    cardinality: i32,
) -> Result<()> {
    let mut fields = load(pool).await?;
    field_bundle::update_field(&mut fields, field_name, label, required, cardinality)?;
    persist(pool, &fields).await?;
    changed(pool).await;
    Ok(())
}

/// Set one key of a field's `settings` (`filterable`, `visibility`).
pub async fn set_field_setting(
    pool: &PgPool,
    field_name: &str,
    key: &str,
    value: serde_json::Value,
) -> Result<()> {
    let mut fields = load(pool).await?;
    field_bundle::set_field_setting(&mut fields, field_name, key, value)?;
    persist(pool, &fields).await?;
    changed(pool).await;
    Ok(())
}

/// Remove a field.
pub async fn delete_field(pool: &PgPool, field_name: &str) -> Result<()> {
    let mut fields = load(pool).await?;
    field_bundle::delete_field(&mut fields, field_name)?;
    persist(pool, &fields).await?;
    changed(pool).await;
    Ok(())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_settings_shape_is_read_as_no_fields() {
        assert_eq!(parse_fields(None), Vec::new());
        assert_eq!(parse_fields(Some(&serde_json::json!({}))), Vec::new());
        assert_eq!(
            parse_fields(Some(&serde_json::json!({"fields": "not an array"}))),
            Vec::new()
        );
    }

    #[test]
    fn a_well_formed_settings_object_parses() {
        let settings = serde_json::json!({
            "fields": [
                {"field_name": "bio", "field_type": "TextLong", "label": "Bio",
                 "required": false, "cardinality": 1, "settings": {}, "personal_data": false}
            ]
        });
        let fields = parse_fields(Some(&settings));
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].field_name, "bio");
    }
}
