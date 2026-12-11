//! The item reference index (BG15b): `item_reference`, one row per item that
//! references another item, per field and per stage.
//!
//! A lookup index, rebuildable from the items' fields, never a second source
//! of truth. Its rows are written in each item write's own transaction by
//! [`crate::content::item_write::apply_row_effects`], from every field that
//! names an item: in this part, `RecordReference` fields.
//!
//! - The rows of an item's row values carry the row's stage (the Live
//!   stage's id for a Live item); the rows of an open stage revision carry
//!   that stage, so a reference added in a stage counts before publish and a
//!   Live edit never drops it. A publish moves them to Live ([`drop_stage`]
//!   after the Live row takes the revision's values, [`move_rows`] for an
//!   item made in the stage); a discard deletes them.
//! - `source_live_published` is true on the Live rows of a source that is
//!   Live and published, and is kept so when its status or stage changes
//!   ([`sync_published`], [`move_rows`]).
//! - No row names its own source, nor an id that is not an item of the
//!   source's blog; `tenant_id` is the source's blog.
//!
//! [`rebuild`] rewrites every item's rows, a batch of items per transaction:
//! `trovato references rebuild`.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use crate::models::stage::LIVE_STAGE_ID;

/// One reference: the source's field and the id it names.
pub(crate) type Reference = (String, Uuid);

/// Whether `definitions` have a field that names items.
pub(crate) fn has_reference_fields(definitions: &[FieldDefinition]) -> bool {
    definitions.iter().any(names_items)
}

/// Whether the field `definition` names items.
fn names_items(definition: &FieldDefinition) -> bool {
    matches!(definition.field_type, FieldType::RecordReference(_))
}

/// The references `fields` hold, given the item type's field definitions:
/// each `(field, id)` once, in order. A reference value is a uuid string,
/// `{"target_id": …}` or `{"value": …}`, or a list of those; anything else
/// names nothing.
pub(crate) fn references_in(
    fields: &Value,
    definitions: &[FieldDefinition],
) -> BTreeSet<Reference> {
    let mut out = BTreeSet::new();
    for definition in definitions.iter().filter(|d| names_items(d)) {
        let mut ids = Vec::new();
        if let Some(value) = fields.get(&definition.field_name) {
            ids_in(value, &mut ids);
        }
        out.extend(
            ids.into_iter()
                .map(|id| (definition.field_name.clone(), id)),
        );
    }
    out
}

/// Push each id `value` names onto `out`.
fn ids_in(value: &Value, out: &mut Vec<Uuid>) {
    match value {
        Value::String(s) => {
            if let Ok(id) = s.trim().parse::<Uuid>() {
                out.push(id);
            }
        }
        Value::Array(values) => values.iter().for_each(|v| ids_in(v, out)),
        Value::Object(map) => {
            if let Some(inner) = map.get("target_id").or_else(|| map.get("value")) {
                ids_in(inner, out);
            }
        }
        _ => {}
    }
}

/// Make the rows of `source` for one stage exactly `references`, in one
/// statement on `conn`: insert the new ones, delete the gone ones, and set
/// `source_live_published` on the rest. `stage` is the open stage revision's
/// stage; `None` is the item row's own (its `stage_id`).
///
/// A reference to the source itself, or to an id that is not an item of the
/// source's blog, writes no row.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn write(
    conn: &mut PgConnection,
    source: Uuid,
    stage: Option<Uuid>,
    references: &BTreeSet<Reference>,
) -> Result<()> {
    let (fields, targets): (Vec<&str>, Vec<Uuid>) =
        references.iter().map(|(f, id)| (f.as_str(), *id)).unzip();
    sqlx::query(
        "WITH src AS ( \
             SELECT id, tenant_id, COALESCE($2, stage_id) AS stage_id, \
                    ($2::uuid IS NULL AND stage_id = $5 AND status = 1) AS published \
             FROM item WHERE id = $1), \
         wanted AS ( \
             SELECT DISTINCT w.field, t.id AS target_id, s.id AS source_id, s.stage_id, \
                    s.published, s.tenant_id \
             FROM src s \
             CROSS JOIN unnest($3::text[], $4::uuid[]) AS w(field, target_id) \
             JOIN item t ON t.id = w.target_id AND t.tenant_id = s.tenant_id \
             WHERE t.id <> s.id), \
         gone AS ( \
             DELETE FROM item_reference r USING src s \
             WHERE r.source_id = s.id AND r.stage_id = s.stage_id \
               AND r.tenant_id = s.tenant_id \
               AND NOT EXISTS (SELECT 1 FROM wanted w \
                               WHERE w.field = r.field AND w.target_id = r.target_id)) \
         INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                     source_live_published, tenant_id) \
         SELECT target_id, source_id, field, stage_id, published, tenant_id FROM wanted \
         ON CONFLICT (target_id, source_id, field, stage_id) DO UPDATE \
             SET source_live_published = EXCLUDED.source_live_published \
             WHERE item_reference.source_live_published \
                   IS DISTINCT FROM EXCLUDED.source_live_published",
    )
    .bind(source)
    .bind(stage)
    .bind(&fields)
    .bind(&targets)
    .bind(LIVE_STAGE_ID)
    .execute(conn)
    .await
    .context("failed to write the item's references")?;
    Ok(())
}

/// Set `source_live_published` on the Live rows of `sources` from each
/// source's status and stage as they are now: after a write that changed a
/// status and not the references.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn sync_published(conn: &mut PgConnection, sources: &[Uuid]) -> Result<()> {
    sqlx::query(
        "UPDATE item_reference r SET source_live_published = (i.stage_id = $2 AND i.status = 1) \
         FROM item i \
         WHERE r.source_id = ANY($1) AND i.id = r.source_id AND r.tenant_id = i.tenant_id \
           AND r.stage_id = $2 \
           AND r.source_live_published IS DISTINCT FROM (i.stage_id = $2 AND i.status = 1)",
    )
    .bind(sources)
    .bind(LIVE_STAGE_ID)
    .execute(conn)
    .await
    .context("failed to update whether the items' references are published")?;
    Ok(())
}

/// Move the rows items `sources` hold on stage `from` to stage `to`, as their
/// rows move (a publish of items made in a stage, a workflow move), with
/// `source_live_published` from each item as it is now. A row `to` already
/// has is kept and updated.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn move_rows(
    conn: &mut PgConnection,
    sources: &[Uuid],
    from: Uuid,
    to: Uuid,
) -> Result<()> {
    if from == to {
        return Ok(());
    }
    sqlx::query(
        "WITH moved AS ( \
             DELETE FROM item_reference WHERE source_id = ANY($1) AND stage_id = $2 \
             RETURNING target_id, source_id, field, tenant_id) \
         INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                     source_live_published, tenant_id) \
         SELECT m.target_id, m.source_id, m.field, $3, \
                ($3 = $4 AND i.stage_id = $4 AND i.status = 1), m.tenant_id \
         FROM moved m JOIN item i ON i.id = m.source_id AND i.tenant_id = m.tenant_id \
         ON CONFLICT (target_id, source_id, field, stage_id) DO UPDATE \
             SET source_live_published = EXCLUDED.source_live_published",
    )
    .bind(sources)
    .bind(from)
    .bind(to)
    .bind(LIVE_STAGE_ID)
    .execute(conn)
    .await
    .context("failed to move the items' references")?;
    Ok(())
}

/// Delete the rows of `sources` on `stage`: the stage's revisions of them
/// were published (their values are the Live row's now) or discarded.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn drop_stage(
    conn: &mut PgConnection,
    sources: &[Uuid],
    stage: Uuid,
) -> Result<()> {
    sqlx::query("DELETE FROM item_reference WHERE source_id = ANY($1) AND stage_id = $2")
        .bind(sources)
        .bind(stage)
        .execute(conn)
        .await
        .context("failed to delete a stage's references")?;
    Ok(())
}

/// The stage and field map of each open stage revision of item `id`.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn pending_revisions(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Vec<(Uuid, Value)>> {
    sqlx::query_as(
        "SELECT p.stage_id, r.fields FROM stage_item_revision p \
         JOIN item_revision r ON r.id = p.revision_id WHERE p.item_id = $1",
    )
    .bind(id)
    .fetch_all(conn)
    .await
    .context("failed to read the item's stage revisions")
}

/// How many items per transaction [`rebuild`] rewrites.
pub const REBUILD_BATCH: i64 = 1_000;

/// What [`rebuild`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebuildReport {
    /// The items whose rows were rewritten.
    pub items: u64,
    /// The rows they hold now.
    pub references: u64,
}

/// Rewrite the `item_reference` rows of every item of the blog `tenant`,
/// walking its items by id ([`REBUILD_BATCH`] per transaction, each item's
/// row locked while its rows are written): its row's references, and each
/// open stage revision's. Idempotent; runs online, beside writes.
///
/// Run inside the blog's scope ([`crate::tenant_scope::scope`]), so each
/// type's field definitions are the ones its items are judged with there.
///
/// # Errors
///
/// A statement's failure; the batches before it stay written.
pub async fn rebuild(pool: &PgPool, tenant: Uuid) -> Result<RebuildReport> {
    let mut report = RebuildReport::default();
    let mut after = Uuid::nil();
    let mut definitions: std::collections::HashMap<String, Vec<FieldDefinition>> =
        std::collections::HashMap::new();
    loop {
        let mut tx = pool
            .begin()
            .await
            .context("failed to start a rebuild batch")?;
        let items: Vec<(Uuid, String, Value)> = sqlx::query_as(
            "SELECT id, type, fields FROM item WHERE tenant_id = $1 AND id > $2 \
             ORDER BY id LIMIT $3 FOR UPDATE",
        )
        .bind(tenant)
        .bind(after)
        .bind(REBUILD_BATCH)
        .fetch_all(&mut *tx)
        .await
        .context("failed to read a batch of items")?;
        let Some(last) = items.last().map(|i| i.0) else {
            break;
        };
        let ids: Vec<Uuid> = items.iter().map(|i| i.0).collect();
        let pending: Vec<(Uuid, Uuid, Value)> = sqlx::query_as(
            "SELECT p.item_id, p.stage_id, r.fields FROM stage_item_revision p \
             JOIN item_revision r ON r.id = p.revision_id WHERE p.item_id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .context("failed to read the items' stage revisions")?;
        for (id, item_type, fields) in &items {
            if !definitions.contains_key(item_type) {
                let loaded =
                    crate::content::file_refs::load_field_definitions(&mut tx, item_type).await?;
                definitions.insert(item_type.clone(), loaded);
            }
            let defs = &definitions[item_type];
            // Rows of a stage the item has no open revision on go.
            let stages: Vec<Uuid> = pending.iter().filter(|p| p.0 == *id).map(|p| p.1).collect();
            sqlx::query(
                "DELETE FROM item_reference r USING item i \
                 WHERE r.source_id = $1 AND i.id = r.source_id \
                   AND r.stage_id <> i.stage_id AND NOT r.stage_id = ANY($2)",
            )
            .bind(id)
            .bind(&stages)
            .execute(&mut *tx)
            .await
            .context("failed to delete the item's stale references")?;
            write(&mut tx, *id, None, &references_in(fields, defs)).await?;
            for (_, stage, revision_fields) in pending.iter().filter(|p| p.0 == *id) {
                write(
                    &mut tx,
                    *id,
                    Some(*stage),
                    &references_in(revision_fields, defs),
                )
                .await?;
            }
        }
        let written: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM item_reference WHERE source_id = ANY($1)")
                .bind(&ids)
                .fetch_one(&mut *tx)
                .await
                .context("failed to count the batch's references")?;
        tx.commit()
            .await
            .context("failed to commit a rebuild batch")?;
        report.items += ids.len() as u64;
        report.references += u64::try_from(written).unwrap_or_default();
        after = last;
    }
    Ok(report)
}

/// [`rebuild`] for the blog named `machine_name`, or for every blog (the
/// network's own site first) when `None`, each inside its own scope. Returns
/// each blog's machine name with what was rebuilt on it.
///
/// # Errors
///
/// No blog with the name, or a statement's failure.
pub async fn rebuild_blogs(
    pool: &PgPool,
    machine_name: Option<&str>,
) -> Result<Vec<(String, RebuildReport)>> {
    use crate::models::tenant::DEFAULT_TENANT_ID;
    let blogs: Vec<(Uuid, String)> = match machine_name {
        Some(name) => {
            let scope = crate::tenant_scope::of_blog(pool, name).await?;
            vec![(scope.tenant, name.to_string())]
        }
        None => {
            sqlx::query_as("SELECT id, machine_name FROM tenant ORDER BY id <> $1, machine_name")
                .bind(DEFAULT_TENANT_ID)
                .fetch_all(pool)
                .await
                .context("failed to list the blogs")?
        }
    };
    let mut reports = Vec::with_capacity(blogs.len());
    for (tenant, name) in blogs {
        let scope = crate::tenant_scope::Scope {
            tenant,
            network_host: tenant == DEFAULT_TENANT_ID,
        };
        let report = crate::tenant_scope::scope(scope, Box::pin(rebuild(pool, tenant)))
            .await
            .with_context(|| format!("failed to rebuild the references of blog '{name}'"))?;
        reports.push((name, report));
    }
    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn definitions() -> Vec<FieldDefinition> {
        vec![
            FieldDefinition::new("field_ref", FieldType::RecordReference("page".into())),
            FieldDefinition::new("field_plain", FieldType::Text { max_length: None }),
        ]
    }

    #[test]
    fn every_stored_shape_of_a_reference_names_its_item_once() {
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let refs = |value: Value| references_in(&json!({ "field_ref": value }), &definitions());
        let one = |id: Uuid| BTreeSet::from([("field_ref".to_string(), id)]);
        assert_eq!(refs(json!(a.to_string())), one(a));
        assert_eq!(refs(json!({ "target_id": a.to_string() })), one(a));
        assert_eq!(refs(json!({ "value": format!(" {a} ") })), one(a));
        assert_eq!(
            refs(json!([a.to_string(), { "target_id": b.to_string() }, a.to_string()])),
            BTreeSet::from([("field_ref".to_string(), a), ("field_ref".to_string(), b)])
        );
        assert_eq!(refs(json!("not an id")), BTreeSet::new());
        assert_eq!(refs(json!(7)), BTreeSet::new());
        assert_eq!(refs(Value::Null), BTreeSet::new());
    }

    #[test]
    fn only_fields_that_name_items_are_read() {
        let a = Uuid::now_v7();
        let refs = references_in(
            &json!({ "field_plain": a.to_string(), "field_other": a.to_string() }),
            &definitions(),
        );
        assert!(refs.is_empty());
        assert!(has_reference_fields(&definitions()));
        assert!(!has_reference_fields(&definitions()[1..]));
    }
}
