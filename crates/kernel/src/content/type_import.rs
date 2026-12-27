//! An import of an item type never deletes content (design "Everything is
//! an item", "Editable types").
//!
//! A config import replaces a type's definition with the file's, so a field
//! the database has and the file lacks would leave the type. That is allowed
//! only for a field no item holds a value in: a value of the live item, or of
//! a stage's open revision of it, counts. Otherwise the import stops before
//! writing anything, naming the type, the field and how many items hold it.
//! The same check runs where the write happens
//! ([`crate::models::ItemType::import_replace`]), so whatever writes a type
//! through config storage is bound by it.

use anyhow::Result;
use serde_json::Value;
use uuid::Uuid;

use crate::models::ItemType;

/// The field names of a type's `settings`.
pub fn field_names(settings: &Value) -> Vec<String> {
    settings
        .get("fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|f| f.get("field_name").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

/// The fields `stored` has and `incoming` (a type's settings) does not.
pub fn removed_fields(stored: &Value, incoming: &Value) -> Vec<String> {
    let kept = field_names(incoming);
    field_names(stored)
        .into_iter()
        .filter(|name| !kept.contains(name))
        .collect()
}

/// The items of a type (`$1`) holding a value in a field (`$2`), in the
/// live row or a stage's open revision. A value is held unless it is absent,
/// null, or an empty string, list or object: the stored shapes of an empty
/// field.
const COUNT_HELD: &str = "SELECT COUNT(*) FROM item i WHERE i.type = $1 AND ( \
     (i.fields -> $2 IS NOT NULL AND i.fields -> $2 NOT IN \
        ('null'::jsonb, '\"\"'::jsonb, '[]'::jsonb, '{}'::jsonb)) \
     OR EXISTS (SELECT 1 FROM stage_item_revision s \
        JOIN item_revision r ON r.id = s.revision_id \
        WHERE s.item_id = i.id AND r.fields -> $2 IS NOT NULL AND r.fields -> $2 NOT IN \
        ('null'::jsonb, '\"\"'::jsonb, '[]'::jsonb, '{}'::jsonb)))";

/// [`COUNT_HELD`] on one site (`$3`).
const COUNT_HELD_ON_SITE: &str = "SELECT COUNT(*) FROM item i WHERE i.type = $1 AND i.tenant_id = $3 AND ( \
     (i.fields -> $2 IS NOT NULL AND i.fields -> $2 NOT IN \
        ('null'::jsonb, '\"\"'::jsonb, '[]'::jsonb, '{}'::jsonb)) \
     OR EXISTS (SELECT 1 FROM stage_item_revision s \
        JOIN item_revision r ON r.id = s.revision_id \
        WHERE s.item_id = i.id AND r.fields -> $2 IS NOT NULL AND r.fields -> $2 NOT IN \
        ('null'::jsonb, '\"\"'::jsonb, '[]'::jsonb, '{}'::jsonb)))";

/// How many items of `item_type` hold a value in `field`, in their live row
/// or in a stage's open revision: on `site` alone for a site's own type, on
/// every site for a network type (whose items are on every site, and whose
/// name no site's own type may take).
pub async fn count_holding<'e>(
    conn: impl sqlx::PgExecutor<'e>,
    site: Option<Uuid>,
    item_type: &str,
    field: &str,
) -> Result<i64> {
    let count = match site {
        Some(site) => {
            sqlx::query_scalar::<_, i64>(COUNT_HELD_ON_SITE)
                .bind(item_type)
                .bind(field)
                .bind(site)
                .fetch_one(conn)
                .await?
        }
        None => {
            sqlx::query_scalar::<_, i64>(COUNT_HELD)
                .bind(item_type)
                .bind(field)
                .fetch_one(conn)
                .await?
        }
    };
    Ok(count)
}

/// The refusal of an import that would drop `field` of `item_type`, which
/// `count` items hold.
pub fn held_message(item_type: &str, field: &str, count: i64) -> String {
    let items = if count == 1 {
        "1 item holds".to_string()
    } else {
        format!("{count} items hold")
    };
    format!(
        "item type '{item_type}': the import would remove the field '{field}', and {items} a \
         value in it (open stage revisions included). Nothing was written. Keep the field in \
         the file, or empty it on those items first."
    )
}

/// Refuse to replace `stored` with `incoming` (its new settings) when that
/// drops a field holding values, with [`held_message`] for the first such
/// field.
///
/// # Errors
///
/// The refusal, or a failed count.
pub async fn refuse_dropping_held(
    conn: &mut sqlx::PgConnection,
    site: Option<Uuid>,
    stored: &ItemType,
    incoming: &Value,
) -> Result<()> {
    for field in removed_fields(&stored.settings, incoming) {
        let count = count_holding(&mut *conn, site, &stored.type_name, &field).await?;
        if count > 0 {
            anyhow::bail!(held_message(&stored.type_name, &field, count));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_removed_field_is_one_the_file_lacks() {
        let stored = json!({ "fields": [{ "field_name": "a" }, { "field_name": "b" }] });
        let incoming = json!({ "fields": [{ "field_name": "b" }, { "field_name": "c" }] });
        assert_eq!(removed_fields(&stored, &incoming), vec!["a".to_string()]);
    }

    #[test]
    fn the_message_names_the_type_the_field_and_the_count() {
        let message = held_message("event", "venue", 3);
        assert!(message.contains("'event'"));
        assert!(message.contains("'venue'"));
        assert!(message.contains("3 items hold"));
        assert!(held_message("event", "venue", 1).contains("1 item holds"));
    }
}
