//! An import of an item type never deletes content (design "Everything is
//! an item", "Editable types").
//!
//! A config import replaces a type's definition with the file's, so a field
//! the database has and the file lacks would leave the type. That is allowed
//! only for a field no item holds a value in: a value of the live item, of a
//! stage's open revision of it, or of one of its translations, counts, and a
//! value is held unless the kernel judges it empty
//! ([`crate::content::constraints::is_empty`]). Otherwise the import stops
//! before writing anything, naming the type, the field and how many items
//! hold it. The same check runs where the write happens
//! ([`crate::models::ItemType::import_replace`]), with the type's items
//! locked, so whatever writes a type through config storage is bound by it.

use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, Result};
use serde_json::Value;
use tokio_stream::StreamExt;
use uuid::Uuid;

use crate::content::constraints;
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

/// The values the items of a type (`$1`) hold in any of the fields `$2`,
/// one row per live item and per open stage revision that has one of those
/// keys: the item's id, and its fields cut down to those keys. One pass for
/// every field asked about.
const HELD: &str = "SELECT i.id, (SELECT jsonb_object_agg(e.key, e.value) \
        FROM jsonb_each(i.fields) AS e WHERE e.key = ANY($2)) \
     FROM item i WHERE i.type = $1 \
        AND jsonb_typeof(i.fields) = 'object' AND jsonb_exists_any(i.fields, $2) \
     UNION ALL \
     SELECT i.id, (SELECT jsonb_object_agg(e.key, e.value) \
        FROM jsonb_each(r.fields) AS e WHERE e.key = ANY($2)) \
     FROM stage_item_revision s JOIN item_revision r ON r.id = s.revision_id \
        JOIN item i ON i.id = s.item_id \
     WHERE i.type = $1 \
        AND jsonb_typeof(r.fields) = 'object' AND jsonb_exists_any(r.fields, $2)";

/// [`HELD`] on one site (`$3`).
const HELD_ON_SITE: &str = "SELECT i.id, (SELECT jsonb_object_agg(e.key, e.value) \
        FROM jsonb_each(i.fields) AS e WHERE e.key = ANY($2)) \
     FROM item i WHERE i.type = $1 AND i.tenant_id = $3 \
        AND jsonb_typeof(i.fields) = 'object' AND jsonb_exists_any(i.fields, $2) \
     UNION ALL \
     SELECT i.id, (SELECT jsonb_object_agg(e.key, e.value) \
        FROM jsonb_each(r.fields) AS e WHERE e.key = ANY($2)) \
     FROM stage_item_revision s JOIN item_revision r ON r.id = s.revision_id \
        JOIN item i ON i.id = s.item_id \
     WHERE i.type = $1 AND i.tenant_id = $3 \
        AND jsonb_typeof(r.fields) = 'object' AND jsonb_exists_any(r.fields, $2)";

/// [`HELD`] for the published translations of the type's items, each counted as
/// the item it translates: the values a translation holds, and the titles it
/// has of links ([`crate::content::translation::WORDS`]). The words of a removed
/// translation are on no screen to be emptied, and stay stored whatever fields
/// the type has.
const HELD_TRANSLATED: &str = "SELECT i.id, (SELECT jsonb_object_agg(e.key, e.value) \
        FROM jsonb_each(w.held) AS e WHERE e.key = ANY($2)) \
     FROM item i JOIN item t ON t.host_id = i.id AND t.kind = 8 AND t.status = 1 \
        CROSS JOIN LATERAL (VALUES (t.fields), \
            ((SELECT jsonb_object_agg(p.key, p.value -> 'title') FROM jsonb_each( \
                CASE jsonb_typeof(t.fields -> '_words') WHEN 'object' \
                THEN t.fields -> '_words' END) AS p))) AS w(held) \
     WHERE i.type = $1 \
        AND CASE WHEN jsonb_typeof(w.held) = 'object' \
            THEN jsonb_exists_any(w.held, $2) ELSE FALSE END";

/// [`HELD_TRANSLATED`] on one site (`$3`).
const HELD_TRANSLATED_ON_SITE: &str = "SELECT i.id, (SELECT jsonb_object_agg(e.key, e.value) \
        FROM jsonb_each(w.held) AS e WHERE e.key = ANY($2)) \
     FROM item i JOIN item t ON t.host_id = i.id AND t.kind = 8 AND t.status = 1 \
        CROSS JOIN LATERAL (VALUES (t.fields), \
            ((SELECT jsonb_object_agg(p.key, p.value -> 'title') FROM jsonb_each( \
                CASE jsonb_typeof(t.fields -> '_words') WHEN 'object' \
                THEN t.fields -> '_words' END) AS p))) AS w(held) \
     WHERE i.type = $1 AND i.tenant_id = $3 \
        AND CASE WHEN jsonb_typeof(w.held) = 'object' \
            THEN jsonb_exists_any(w.held, $2) ELSE FALSE END";

/// Lock every item of a type (`$1`) until the transaction ends: a write to
/// one, or a new revision of one (whose foreign key shares the item's lock),
/// waits for the import, and a new item waits on the type's own lock.
const LOCK_ITEMS: &str = "SELECT i.id FROM item i WHERE i.type = $1 ORDER BY i.id FOR UPDATE";

/// [`LOCK_ITEMS`] on one site (`$2`).
const LOCK_ITEMS_ON_SITE: &str =
    "SELECT i.id FROM item i WHERE i.type = $1 AND i.tenant_id = $2 ORDER BY i.id FOR UPDATE";

/// Add each item of `rows` that holds a value in a field to that field's
/// set.
async fn gather_held(
    conn: &mut sqlx::PgConnection,
    sql: &'static str,
    site: Option<Uuid>,
    item_type: &str,
    fields: &[String],
    held: &mut BTreeMap<String, HashSet<Uuid>>,
) -> Result<()> {
    let mut query = sqlx::query_as::<_, (Uuid, Option<Value>)>(sql)
        .bind(item_type)
        .bind(fields);
    if let Some(site) = site {
        query = query.bind(site);
    }
    let mut rows = query.fetch(&mut *conn);
    while let Some(row) = rows.next().await {
        let (id, values) = row.context("failed to read the values of removed fields")?;
        for (field, value) in values
            .as_ref()
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if !constraints::is_empty(Some(value))
                && let Some(items) = held.get_mut(field)
            {
                items.insert(id);
            }
        }
    }
    Ok(())
}

/// How many items of `item_type` hold a value in each of `fields`, in their
/// live row, in a stage's open revision or in a translation: on `site` alone
/// for a site's own type, on every site for a network type (whose items are
/// on every site, and whose name no site's own type may take). Every field
/// asked about is in the map, 0 when no item holds it; the items are read
/// once for all of them.
///
/// # Errors
///
/// When the values cannot be read.
pub async fn count_holding(
    conn: &mut sqlx::PgConnection,
    site: Option<Uuid>,
    item_type: &str,
    fields: &[String],
) -> Result<BTreeMap<String, i64>> {
    let mut held: BTreeMap<String, HashSet<Uuid>> =
        fields.iter().map(|f| (f.clone(), HashSet::new())).collect();
    if fields.is_empty() {
        return Ok(BTreeMap::new());
    }
    let (live, translated) = match site {
        Some(_) => (HELD_ON_SITE, HELD_TRANSLATED_ON_SITE),
        None => (HELD, HELD_TRANSLATED),
    };
    gather_held(&mut *conn, live, site, item_type, fields, &mut held).await?;
    gather_held(&mut *conn, translated, site, item_type, fields, &mut held).await?;
    Ok(held
        .into_iter()
        .map(|(field, items)| (field, i64::try_from(items.len()).unwrap_or(i64::MAX)))
        .collect())
}

/// [`count_holding`] on a connection of `pool`.
///
/// # Errors
///
/// When no connection is free or the values cannot be read.
pub async fn count_holding_in(
    pool: &sqlx::PgPool,
    site: Option<Uuid>,
    item_type: &str,
    fields: &[String],
) -> Result<BTreeMap<String, i64>> {
    let mut conn = pool.acquire().await.context("failed to get a connection")?;
    count_holding(&mut conn, site, item_type, fields).await
}

/// The refusal of an import that would drop `field` of `item_type`, which
/// `count` items hold, found before the import wrote anything.
pub fn held_message(item_type: &str, field: &str, count: i64) -> String {
    format!(
        "{} Nothing was written. Keep the field in the file, or empty it on those items first.",
        held_reason(item_type, field, count)
    )
}

/// What a refusal says about `field` of `item_type`, which `count` items
/// hold.
fn held_reason(item_type: &str, field: &str, count: i64) -> String {
    let items = if count == 1 {
        "1 item holds".to_string()
    } else {
        format!("{count} items hold")
    };
    format!(
        "item type '{item_type}': the import would remove the field '{field}', and {items} a \
         value in it (open stage revisions and translations included)."
    )
}

/// The refusal of the type's own write, when a value arrived in `field` after
/// the import's first check: this type is not written, and what the import
/// wrote before it stays.
pub fn held_at_write_message(item_type: &str, field: &str, count: i64) -> String {
    format!(
        "{} This type was not written; entries the import wrote before it were. Keep the field \
         in the file, or empty it on those items, and import again.",
        held_reason(item_type, field, count)
    )
}

/// Refuse to replace `stored` with `incoming` (its new settings) when that
/// drops a field holding values, with [`held_at_write_message`] for the
/// first such field. The type's items are locked first, in `conn`'s
/// transaction, so no value arrives between the count and the write.
///
/// # Errors
///
/// The refusal, or a failed lock or count.
pub async fn refuse_dropping_held(
    conn: &mut sqlx::PgConnection,
    site: Option<Uuid>,
    stored: &ItemType,
    incoming: &Value,
) -> Result<()> {
    let removed = removed_fields(&stored.settings, incoming);
    if removed.is_empty() {
        return Ok(());
    }
    let locked = match site {
        Some(site) => {
            sqlx::query(LOCK_ITEMS_ON_SITE)
                .bind(&stored.type_name)
                .bind(site)
                .execute(&mut *conn)
                .await
        }
        None => {
            sqlx::query(LOCK_ITEMS)
                .bind(&stored.type_name)
                .execute(&mut *conn)
                .await
        }
    };
    locked.context("failed to lock the type's items")?;
    let counts = count_holding(&mut *conn, site, &stored.type_name, &removed).await?;
    for field in &removed {
        let count = counts.get(field).copied().unwrap_or(0);
        if count > 0 {
            anyhow::bail!(held_at_write_message(&stored.type_name, field, count));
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
