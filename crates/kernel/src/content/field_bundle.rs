//! The field list operations account fields (`content::account_field`) and
//! profile types (`content::profile_type`) share with content types
//! (`content::type_registry::ContentTypeRegistry`), factored out so B292
//! did not have to choose between duplicating `ContentTypeRegistry`'s field
//! CRUD a second time or destabilizing that module to make room for a third
//! caller.
//!
//! Pure list operations only: each caller owns its own storage (an
//! `item_type` row for a content type, the singleton `account_field_settings`
//! row for account fields, a `profile_type` row for a profile type) and is
//! responsible for loading the current field list, calling these, and
//! persisting the result.

use anyhow::{Context, Result};
use sqlx::PgPool;
use trovato_sdk::types::{FieldDefinition, FieldType};

/// Why a field could not be added. The `Display` text is what the admin
/// screens show.
#[derive(Debug, thiserror::Error)]
pub enum AddFieldError {
    /// A field with this machine name already exists on the bundle.
    #[error("A field with machine name {field_name} already exists on this type.")]
    DuplicateFieldName {
        /// The machine name that was already taken.
        field_name: String,
    },

    /// The `field_type` string is not one the kernel knows.
    #[error("Unknown field type: {field_type}")]
    UnknownFieldType {
        /// The unrecognised type string, as submitted.
        field_type: String,
    },

    /// A category reference field was asked for without naming its category.
    #[error("Category is required for a category reference field.")]
    CategoryRequired,

    /// A category reference field named a category that does not exist.
    #[error("Unknown category: {category}")]
    UnknownCategory {
        /// The category machine name, as submitted.
        category: String,
    },

    /// Loading or writing the field list failed.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Map a `field_type` form value to the field type it names. `None` for
/// anything unrecognised. The same strings
/// `content::type_registry::parse_field_type` accepts: the `value` attributes
/// of the Type select the admin screens share.
pub fn parse_field_type(field_type: &str) -> Option<FieldType> {
    Some(match field_type {
        "text" => FieldType::Text { max_length: None },
        "text_long" => FieldType::TextLong,
        "integer" => FieldType::Integer,
        "float" => FieldType::Float,
        "boolean" => FieldType::Boolean,
        "date" => FieldType::Date,
        "email" => FieldType::Email,
        "record_reference" => FieldType::RecordReference(String::new()),
        "category_reference" => FieldType::CategoryReference(String::new()),
        "file" => FieldType::File,
        "compound" => FieldType::Compound {
            allowed_types: vec![],
            min_items: None,
            max_items: None,
        },
        "blocks" => FieldType::Blocks,
        _ => return None,
    })
}

/// `category` if a category with that machine name exists.
pub async fn existing_category(pool: &PgPool, category: &str) -> Result<String, AddFieldError> {
    let category = category.trim();
    if category.is_empty() {
        return Err(AddFieldError::CategoryRequired);
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM category WHERE id = $1)")
        .bind(category)
        .fetch_one(pool)
        .await
        .context("failed to look the category up")?;
    if exists {
        Ok(category.to_string())
    } else {
        Err(AddFieldError::UnknownCategory {
            category: category.to_string(),
        })
    }
}

/// Add a field to `fields`, refusing a duplicate machine name or an unknown
/// type. `category` resolves a `category_reference` field's target (already
/// checked to exist by [`existing_category`]); every other kind ignores it.
pub fn add_field(
    fields: &mut Vec<FieldDefinition>,
    field_name: &str,
    field_label: &str,
    field_type: &str,
    category: Option<String>,
) -> Result<(), AddFieldError> {
    if fields.iter().any(|f| f.field_name == field_name) {
        return Err(AddFieldError::DuplicateFieldName {
            field_name: field_name.to_string(),
        });
    }
    let field_type =
        parse_field_type(field_type).ok_or_else(|| AddFieldError::UnknownFieldType {
            field_type: field_type.to_string(),
        })?;
    let field_type = match field_type {
        FieldType::CategoryReference(_) => {
            FieldType::CategoryReference(category.ok_or(AddFieldError::CategoryRequired)?)
        }
        other => other,
    };
    fields.push(FieldDefinition {
        field_name: field_name.to_string(),
        field_type,
        label: field_label.to_string(),
        required: false,
        cardinality: 1,
        settings: serde_json::Value::Object(serde_json::Map::new()),
        personal_data: false,
    });
    Ok(())
}

/// Update a field's label, required flag and cardinality.
pub fn update_field(
    fields: &mut [FieldDefinition],
    field_name: &str,
    label: &str,
    required: bool,
    cardinality: i32,
) -> Result<()> {
    let field = fields
        .iter_mut()
        .find(|f| f.field_name == field_name)
        .context("field not found")?;
    field.label = label.to_string();
    field.required = required;
    field.cardinality = cardinality;
    Ok(())
}

/// Set one key of a field's `settings`, keeping the rest. Used for
/// `filterable` (B207) and `visibility` (B292: public/members/private).
pub fn set_field_setting(
    fields: &mut [FieldDefinition],
    field_name: &str,
    key: &str,
    value: serde_json::Value,
) -> Result<()> {
    let field = fields
        .iter_mut()
        .find(|f| f.field_name == field_name)
        .context("field not found")?;
    if !field.settings.is_object() {
        field.settings = serde_json::Value::Object(serde_json::Map::new());
    }
    if let Some(settings) = field.settings.as_object_mut() {
        settings.insert(key.to_string(), value);
    }
    Ok(())
}

/// Remove a field, refusing when there was none by that name.
pub fn delete_field(fields: &mut Vec<FieldDefinition>, field_name: &str) -> Result<()> {
    let before = fields.len();
    fields.retain(|f| f.field_name != field_name);
    if fields.len() == before {
        anyhow::bail!("field '{field_name}' not found");
    }
    Ok(())
}
