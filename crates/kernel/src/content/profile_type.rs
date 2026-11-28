//! Profile types (B292): zero or more named field bundles an account may
//! carry one of each, every type its own tab on the profile edit page.
//!
//! Stored in `profile_type`, one row per type, cached process-wide the same
//! way `content::account_field` caches the account field bundle (a plain
//! `RwLock`, reloaded on write and bumped through `CacheKind::ProfileFields`
//! for other servers) — writes are an admin action, not a per-request path.
//!
//! A type's field *values* for one account live in `user_profile`, one row
//! per `(user_id, profile_type)`; see `models::user_profile`.

use std::sync::{Arc, LazyLock, RwLock};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use trovato_sdk::types::FieldDefinition;

use super::field_bundle::{self, AddFieldError};

/// A profile type as the registry holds it: its fields and its own
/// settings, parsed out of the stored row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileType {
    pub type_name: String,
    pub label: String,
    pub description: String,
    /// Shown on the registration form to a role this type applies to.
    #[serde(default)]
    pub shown_at_registration: bool,
    /// A qualifying role always carries this profile: it is created with
    /// empty field values as soon as the account gets the role (registration
    /// or a later role grant) rather than offered as something to add.
    #[serde(default)]
    pub required: bool,
    /// Role machine names this type applies to. Empty means every role.
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub fields: Vec<FieldDefinition>,
}

impl ProfileType {
    /// Whether `role_names` (a user's roles) qualify for this type.
    pub fn applies_to_roles(&self, role_names: &[String]) -> bool {
        self.roles.is_empty() || self.roles.iter().any(|r| role_names.contains(r))
    }

    /// The `item_type` string this type's `tap_field_access` dispatches and
    /// field-access cache entries are keyed under.
    pub fn item_type_key(&self) -> String {
        item_type_key(&self.type_name)
    }
}

/// The `item_type` string for a profile type's field-access decisions:
/// `profile:<type_name>`, so a plugin's `tap_field_access` handler can tell
/// an account field (`content::account_field::ITEM_TYPE_KEY`, `"account"`)
/// apart from a profile type's own fields, and one profile type's fields
/// from another's.
pub fn item_type_key(type_name: &str) -> String {
    format!("profile:{type_name}")
}

static REGISTRY: LazyLock<RwLock<Arc<Vec<ProfileType>>>> =
    LazyLock::new(|| RwLock::new(Arc::new(Vec::new())));

/// Every profile type.
pub fn all() -> Arc<Vec<ProfileType>> {
    match REGISTRY.read() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

/// One profile type by machine name.
pub fn get(type_name: &str) -> Option<ProfileType> {
    all().iter().find(|t| t.type_name == type_name).cloned()
}

/// Every profile type shown on the registration form for an account that
/// will hold `role_names`: `shown_at_registration` is a separate setting
/// from `required` — a required type an admin does not want asked about at
/// signup is still auto-attached (empty) by [`required_for_roles`], just not
/// offered here.
pub fn shown_at_registration(role_names: &[String]) -> Vec<ProfileType> {
    all()
        .iter()
        .filter(|t| t.shown_at_registration && t.applies_to_roles(role_names))
        .cloned()
        .collect()
}

/// Every profile type a `required` account with `role_names` must carry.
pub fn required_for_roles(role_names: &[String]) -> Vec<ProfileType> {
    all()
        .iter()
        .filter(|t| t.required && t.applies_to_roles(role_names))
        .cloned()
        .collect()
}

fn replace(types: Vec<ProfileType>) {
    let types = Arc::new(types);
    match REGISTRY.write() {
        Ok(mut guard) => *guard = types,
        Err(poisoned) => *poisoned.into_inner() = types,
    }
}

/// Load the stored profile types into the registry.
pub async fn reload(pool: &PgPool) -> Result<()> {
    replace(list(pool).await?);
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Row {
    type_name: String,
    label: String,
    description: String,
    settings: serde_json::Value,
}

fn row_to_type(row: Row) -> ProfileType {
    let fields = row
        .settings
        .get("fields")
        .cloned()
        .map(|raw| {
            serde_json::from_value(raw).unwrap_or_else(|e| {
                tracing::warn!(
                    type_name = %row.type_name,
                    error = %e,
                    "failed to parse profile_type.settings.fields; reading as having no fields"
                );
                Vec::new()
            })
        })
        .unwrap_or_default();
    let shown_at_registration = row
        .settings
        .get("shown_at_registration")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let required = row
        .settings
        .get("required")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let roles = row
        .settings
        .get("roles")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    ProfileType {
        type_name: row.type_name,
        label: row.label,
        description: row.description,
        shown_at_registration,
        required,
        roles,
        fields,
    }
}

/// Every stored profile type row, for the registry and for config export.
pub(crate) async fn list(pool: &PgPool) -> Result<Vec<ProfileType>> {
    let rows: Vec<Row> =
        sqlx::query_as("SELECT type_name, label, description, settings FROM profile_type ORDER BY label")
            .fetch_all(pool)
            .await
            .context("failed to list profile types")?;
    Ok(rows.into_iter().map(row_to_type).collect())
}

pub(crate) async fn load_one(pool: &PgPool, type_name: &str) -> Result<Option<ProfileType>> {
    let row: Option<Row> = sqlx::query_as(
        "SELECT type_name, label, description, settings FROM profile_type WHERE type_name = $1",
    )
    .bind(type_name)
    .fetch_optional(pool)
    .await
    .context("failed to load profile type")?;
    Ok(row.map(row_to_type))
}

fn to_settings(t: &ProfileType) -> Result<serde_json::Value> {
    Ok(serde_json::json!({
        "fields": serde_json::to_value(&t.fields).context("serialize fields")?,
        "shown_at_registration": t.shown_at_registration,
        "required": t.required,
        "roles": t.roles,
    }))
}

async fn persist(pool: &PgPool, t: &ProfileType) -> Result<()> {
    let settings = to_settings(t)?;
    sqlx::query(
        "UPDATE profile_type SET label = $2, description = $3, settings = $4, changed = NOW() \
         WHERE type_name = $1",
    )
    .bind(&t.type_name)
    .bind(&t.label)
    .bind(&t.description)
    .bind(settings)
    .execute(pool)
    .await
    .context("failed to save profile type")?;
    Ok(())
}

/// Reload this process's copy and tell every other server to reload theirs.
async fn changed(pool: &PgPool) {
    if let Err(e) = reload(pool).await {
        tracing::warn!(error = %e, "failed to reload profile types after a change");
    }
    crate::cache::generation::bump(crate::cache::generation::CacheKind::ProfileFields);
}

/// Why a profile type could not be created.
#[derive(Debug, thiserror::Error)]
pub enum CreateProfileTypeError {
    /// A row with this machine name already exists.
    #[error("A profile type with machine name '{type_name}' already exists.")]
    AlreadyExists {
        /// The machine name that was already taken.
        type_name: String,
    },
    /// Writing the row failed.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Create a new profile type.
pub async fn create(
    pool: &PgPool,
    type_name: &str,
    label: &str,
    description: &str,
    shown_at_registration: bool,
    required: bool,
    roles: Vec<String>,
) -> Result<(), CreateProfileTypeError> {
    let t = ProfileType {
        type_name: type_name.to_string(),
        label: label.to_string(),
        description: description.to_string(),
        shown_at_registration,
        required,
        roles,
        fields: Vec::new(),
    };
    let settings = to_settings(&t)?;
    let inserted = sqlx::query(
        "INSERT INTO profile_type (type_name, label, description, settings) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (type_name) DO NOTHING",
    )
    .bind(&t.type_name)
    .bind(&t.label)
    .bind(&t.description)
    .bind(settings)
    .execute(pool)
    .await
    .context("failed to create profile type")?;
    if inserted.rows_affected() == 0 {
        return Err(CreateProfileTypeError::AlreadyExists {
            type_name: type_name.to_string(),
        });
    }
    changed(pool).await;
    Ok(())
}

/// Update a profile type's label, description and type-level settings. The
/// field list is untouched: that belongs to `add_field`/`update_field`/
/// `delete_field`.
pub async fn update(
    pool: &PgPool,
    type_name: &str,
    label: &str,
    description: &str,
    shown_at_registration: bool,
    required: bool,
    roles: Vec<String>,
) -> Result<()> {
    let mut t = load_one(pool, type_name)
        .await?
        .context("profile type not found")?;
    t.label = label.to_string();
    t.description = description.to_string();
    t.shown_at_registration = shown_at_registration;
    t.required = required;
    t.roles = roles;
    persist(pool, &t).await?;
    changed(pool).await;
    Ok(())
}

/// Create or wholly overwrite a profile type (config import/export): every
/// field this row carries, `to_settings(t)`'s shape, written as given. The
/// admin screens go through [`create`] and [`update`] instead, which leave
/// the field list to [`add_field`]/[`update_field`]/[`delete_field`].
pub async fn upsert_full(pool: &PgPool, t: &ProfileType) -> Result<()> {
    let settings = to_settings(t)?;
    sqlx::query(
        "INSERT INTO profile_type (type_name, label, description, settings) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (type_name) DO UPDATE SET \
             label = EXCLUDED.label, description = EXCLUDED.description, \
             settings = EXCLUDED.settings, changed = NOW()",
    )
    .bind(&t.type_name)
    .bind(&t.label)
    .bind(&t.description)
    .bind(settings)
    .execute(pool)
    .await
    .context("failed to save profile type")?;
    changed(pool).await;
    Ok(())
}

/// Delete a profile type. Every account's `user_profile` row of this type
/// goes with it (`ON DELETE CASCADE`).
pub async fn delete(pool: &PgPool, type_name: &str) -> Result<bool> {
    let result = sqlx::query("DELETE FROM profile_type WHERE type_name = $1")
        .bind(type_name)
        .execute(pool)
        .await
        .context("failed to delete profile type")?;
    changed(pool).await;
    Ok(result.rows_affected() > 0)
}

/// Add a field to a profile type.
pub async fn add_field(
    pool: &PgPool,
    type_name: &str,
    field_name: &str,
    field_label: &str,
    field_type: &str,
    category: Option<&str>,
) -> Result<(), AddFieldError> {
    let mut t = load_one(pool, type_name)
        .await?
        .context("profile type not found")?;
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
    field_bundle::add_field(&mut t.fields, field_name, field_label, field_type, category)?;
    persist(pool, &t).await?;
    changed(pool).await;
    Ok(())
}

/// Update a field's label, required flag and cardinality.
pub async fn update_field(
    pool: &PgPool,
    type_name: &str,
    field_name: &str,
    label: &str,
    required: bool,
    cardinality: i32,
) -> Result<()> {
    let mut t = load_one(pool, type_name)
        .await?
        .context("profile type not found")?;
    field_bundle::update_field(&mut t.fields, field_name, label, required, cardinality)?;
    persist(pool, &t).await?;
    changed(pool).await;
    Ok(())
}

/// Set one key of a field's `settings` (`filterable`, `visibility`).
pub async fn set_field_setting(
    pool: &PgPool,
    type_name: &str,
    field_name: &str,
    key: &str,
    value: serde_json::Value,
) -> Result<()> {
    let mut t = load_one(pool, type_name)
        .await?
        .context("profile type not found")?;
    field_bundle::set_field_setting(&mut t.fields, field_name, key, value)?;
    persist(pool, &t).await?;
    changed(pool).await;
    Ok(())
}

/// Remove a field from a profile type.
pub async fn delete_field(pool: &PgPool, type_name: &str, field_name: &str) -> Result<()> {
    let mut t = load_one(pool, type_name)
        .await?
        .context("profile type not found")?;
    field_bundle::delete_field(&mut t.fields, field_name)?;
    persist(pool, &t).await?;
    changed(pool).await;
    Ok(())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn member() -> ProfileType {
        ProfileType {
            type_name: "member".to_string(),
            label: "Member".to_string(),
            description: String::new(),
            shown_at_registration: true,
            required: false,
            roles: vec!["member".to_string()],
            fields: Vec::new(),
        }
    }

    #[test]
    fn a_type_with_no_roles_applies_to_every_role() {
        let mut t = member();
        t.roles.clear();
        assert!(t.applies_to_roles(&["anything".to_string()]));
        assert!(t.applies_to_roles(&[]));
    }

    #[test]
    fn a_type_with_roles_applies_only_to_those() {
        let t = member();
        assert!(t.applies_to_roles(&["member".to_string()]));
        assert!(!t.applies_to_roles(&["author".to_string()]));
    }

    #[test]
    fn the_item_type_key_is_namespaced() {
        assert_eq!(item_type_key("member"), "profile:member");
    }
}
