//! The one judgement of an item's field values on a write: every field's
//! declared constraints ([`crate::content::constraints::check`]), then the
//! shape, cardinality, category and plugin kind checks
//! ([`crate::content::field_values::check_field_values`]), and, before both,
//! each plugin kind's `tap_field_validate`.
//!
//! Every write path calls it: `ItemService` create and update (the admin and
//! item forms, the JSON API, MCP, plugin `save-item`), `trovato import`
//! (through `ItemService::check_imported_fields`) and config import of items
//! (the pure [`check_values`], with the category map of the set it imports).
//!
//! An update is judged twice. The first judgement, before the write
//! transaction, answers a form quickly and runs the plugin taps; the second,
//! [`LockedCheck::run`], runs inside the transaction once the item row is
//! locked, against the values read under the lock rather than the copy the
//! update started from (which can come from the in-process item cache and be
//! stale). Only the kernel's pure checks run there: a plugin call must not
//! hold a pooled connection.

use std::collections::HashMap;

use anyhow::Result;
use serde_json::Value;
use sqlx::PgConnection;
use sqlx::pool::PoolConnection;
use sqlx::{PgPool, Postgres};
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use crate::content::constraints;
use crate::content::field_kinds::FieldKinds;
use crate::content::field_values::{self, FieldValueError, InvalidFieldValues};
use crate::tap::{RequestServices, TapDispatcher};

/// Judge `fields` against `definitions`: every refusal, or none.
///
/// The pure part of the check: constraints first, then the shape,
/// cardinality, category and plugin kind structure checks. `previous` is the
/// stored field map on an update (a field the write leaves as it was is not
/// judged again); `tag_categories` maps each tag uuid the write names to its
/// category, as for [`field_values::check_field_values`].
pub fn check_values(
    fields: &Value,
    definitions: &[FieldDefinition],
    previous: Option<&Value>,
    tag_categories: &HashMap<Uuid, String>,
    kinds: &FieldKinds,
) -> Vec<FieldValueError> {
    let mut errors: Vec<FieldValueError> = definitions
        .iter()
        .flat_map(|d| constraints::check(d, previous, fields))
        .collect();
    errors.extend(field_values::check_field_values(
        fields,
        definitions,
        previous,
        tag_categories,
        kinds,
    ));
    errors
}

/// [`check_values`] for one write, with the tags it names looked up on
/// `conn`: the categories it read, or `Err` carrying [`InvalidFieldValues`].
async fn check_values_in(
    conn: &mut PgConnection,
    definitions: &[FieldDefinition],
    fields: &Value,
    previous: Option<&Value>,
    kinds: &FieldKinds,
) -> Result<HashMap<Uuid, String>> {
    let ids = field_values::category_tag_ids(fields, definitions, previous);
    let categories = field_values::tag_categories(conn, &ids).await?;
    let errors = check_values(fields, definitions, previous, &categories, kinds);
    if errors.is_empty() {
        Ok(categories)
    } else {
        Err(InvalidFieldValues(errors).into())
    }
}

/// The whole judgement of one write's `fields`, already in their canonical
/// shape: the plugin kinds' `tap_field_validate` (which may normalise the
/// values it accepts), then [`check_values`] with the tags looked up.
///
/// `conn` is the connection the caller read the definitions on: kept for the
/// tag lookup when no plugin declares a kind, let go across the plugin calls
/// otherwise (a validate tap may itself need a pooled connection, and one
/// held while waiting for it starves the pool).
///
/// Returns what [`LockedCheck`] needs to judge the write again under the row
/// lock.
///
/// # Errors
///
/// [`InvalidFieldValues`] for a refused value, or the lookup's failure.
#[allow(clippy::too_many_arguments)] // Each is one thing the check needs; a struct would only rename them.
pub(crate) async fn check_item(
    pool: &PgPool,
    conn: PoolConnection<Postgres>,
    dispatcher: &TapDispatcher,
    services: &RequestServices,
    kinds: &FieldKinds,
    definitions: Vec<FieldDefinition>,
    fields: &mut Value,
    previous: Option<&Value>,
) -> Result<LockedCheck> {
    let mut conn = if kinds.is_empty() {
        conn
    } else {
        drop(conn);
        crate::content::field_kind_taps::validate(
            dispatcher,
            services,
            kinds,
            &definitions,
            fields,
            previous,
        )
        .await?;
        pool.acquire().await?
    };
    let categories = check_values_in(&mut conn, &definitions, fields, previous, kinds).await?;
    Ok(LockedCheck {
        definitions,
        kinds: kinds.clone(),
        categories,
    })
}

/// The kernel's pure checks of one write, to run again inside its
/// transaction against the values read under the row lock.
#[derive(Debug, Clone, Default)]
pub struct LockedCheck {
    definitions: Vec<FieldDefinition>,
    kinds: FieldKinds,
    /// The categories of the tags the first judgement looked up.
    categories: HashMap<Uuid, String>,
}

impl LockedCheck {
    /// The field definitions the write was judged with.
    pub fn definitions(&self) -> &[FieldDefinition] {
        &self.definitions
    }

    /// Judge `fields` again with `locked`, the field map read under the row
    /// lock, as the stored values: a field the first judgement took as
    /// unchanged can have changed under it.
    ///
    /// A tag the first judgement did not look up (its field looked unchanged
    /// then) is looked up on `conn`, inside the transaction; otherwise no
    /// statement runs.
    ///
    /// # Errors
    ///
    /// [`InvalidFieldValues`] for a refused value, or the lookup's failure;
    /// the caller rolls its transaction back.
    pub async fn run(&self, conn: &mut PgConnection, fields: &Value, locked: &Value) -> Result<()> {
        let missing: Vec<Uuid> =
            field_values::category_tag_ids(fields, &self.definitions, Some(locked))
                .into_iter()
                .filter(|id| !self.categories.contains_key(id))
                .collect();
        let errors = if missing.is_empty() {
            check_values(
                fields,
                &self.definitions,
                Some(locked),
                &self.categories,
                &self.kinds,
            )
        } else {
            let mut categories = self.categories.clone();
            categories.extend(field_values::tag_categories(conn, &missing).await?);
            check_values(
                fields,
                &self.definitions,
                Some(locked),
                &categories,
                &self.kinds,
            )
        };
        if errors.is_empty() {
            Ok(())
        } else {
            Err(InvalidFieldValues(errors).into())
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use trovato_sdk::types::FieldType;

    #[test]
    fn constraints_and_cardinality_refuse_together() {
        let mut code =
            FieldDefinition::new("code", FieldType::Text { max_length: None }).label("Code");
        code.settings = json!({ "constraints": { "max_length": 2 } });
        let mut many = FieldDefinition::new("many", FieldType::Integer).label("Many");
        many.cardinality = 1;
        let errors = check_values(
            &json!({ "code": "abc", "many": [1, 2] }),
            &[code, many],
            None,
            &HashMap::new(),
            &FieldKinds::default(),
        );
        let codes: Vec<(&str, &str)> = errors.iter().map(|e| (e.field.as_str(), e.code)).collect();
        assert_eq!(
            codes,
            vec![
                ("code", constraints::MAX_LENGTH),
                ("many", constraints::CARDINALITY)
            ]
        );
    }
}
