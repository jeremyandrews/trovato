//! The item reference index (BG15b): `item_reference`, one row per item that
//! references another item, per field and per stage.
//!
//! A lookup index, rebuildable from the items' fields, never a second source
//! of truth. Its rows are written in each item write's own transaction by
//! [`crate::content::item_write::apply_row_effects`], from every field that
//! names an item: `RecordReference` fields, `Link` fields whose value names an
//! item (`target_item`, BG15 part 18), and `File` fields (BG15 part 2a),
//! whose value, a file id, names the media item that owns the file
//! (`file_managed.media_id`, [`crate::content::media`]). A file's path embedded
//! in any field's text (`/files/{path}`, `local://{path}`: an image in a
//! body, what `file_refs` finds) names the same media item,
//! under the field that holds it. A media item's own source field names the
//! item itself, so it writes no row.
//!
//! - The rows of an item's row values carry the row's stage (the Live
//!   stage's id for a Live item); the rows of an open stage revision carry
//!   that stage, so a reference added in a stage counts before publish and a
//!   Live edit never drops it. A publish moves them to Live (`drop_stage`
//!   after the Live row takes the revision's values, `move_rows` for an
//!   item made in the stage); a discard deletes them.
//! - `source_live_published` is true on the Live rows of a source that is
//!   Live and published. The `item_reference_published` trigger keeps it
//!   when the source's status changes, whatever writes it; `move_rows` when
//!   its stage does.
//! - `public_use` is true on the rows that show their media item's file to
//!   every visitor, and counted ([`crate::aggregate::media_uses`]).
//! - No row names its own source, nor an id that is not an item of the
//!   source's site; `tenant_id` is the source's site. A source written before
//!   its target exists (an import, where records keep their ids and come in
//!   any order) has its rows written again once the import's items are all
//!   stored ([`refresh`]).
//!
//! [`rebuild`] rewrites every item's rows, a batch of items per transaction:
//! `trovato references rebuild`.

use std::collections::{BTreeSet, HashMap};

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

/// Whether the field `definition` names items: a `RecordReference`, a `Link`,
/// which may name the item it leads to, a `Media` field, or a `File` field, which
/// names the media item owning each file.
#[allow(deprecated)] // `File` values keep their uses for as long as they are stored.
fn names_items(definition: &FieldDefinition) -> bool {
    matches!(
        definition.field_type,
        FieldType::RecordReference(_) | FieldType::Link | FieldType::Media | FieldType::File
    )
}

/// The `File` fields of `definitions`, by name: the fields whose values
/// [`write()`] maps through `file_managed.media_id` to their media items.
pub(crate) fn file_fields(definitions: &[FieldDefinition]) -> Vec<String> {
    definitions
        .iter()
        .filter(|d| crate::content::file_refs::is_file_field(d))
        .map(|d| d.field_name.clone())
        .collect()
}

/// The references `fields` hold, given the item type's field definitions:
/// each `(field, id)` once, in order. A reference value is a uuid string,
/// `{"target_id": …}` or `{"value": …}`, or a list of those; a `Link` value
/// names its `target_item`; a `File` value
/// is what `file_refs::file_field_ids` reads (a file id or a list of them);
/// anything else names nothing.
pub(crate) fn references_in(
    fields: &Value,
    definitions: &[FieldDefinition],
) -> BTreeSet<Reference> {
    let mut out = BTreeSet::new();
    for definition in definitions.iter().filter(|d| names_items(d)) {
        let mut ids = BTreeSet::new();
        let value = fields.get(&definition.field_name);
        if crate::content::file_refs::is_file_field(definition) {
            // A `File` value as the file references read it, so the index
            // names the media item of exactly the files the item attaches.
            ids.extend(crate::content::file_refs::file_field_ids(value));
        } else if matches!(definition.field_type, FieldType::Link) {
            // Its `value` and `target_id`, if any, are no part of a link.
            ids.extend(
                crate::content::field_value::form_values(value)
                    .into_iter()
                    .filter_map(crate::content::field_value::link_target),
            );
        } else if let Some(value) = value {
            ids_in(value, &mut ids);
        }
        out.extend(
            ids.into_iter()
                .map(|id| (definition.field_name.clone(), id)),
        );
    }
    out
}

/// Add each id `value` names to `out`.
pub(crate) fn ids_in(value: &Value, out: &mut BTreeSet<Uuid>) {
    match value {
        Value::String(s) => {
            if let Ok(id) = s.trim().parse::<Uuid>() {
                out.insert(id);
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

/// Whether the reference row `reference` is not by a `Link` of its source, the
/// `item` row `source` (names written in code): constant SQL. A page that links
/// to a media item shows nothing of it, so the link is no use of it, and opens
/// it to nobody: it would open the very item it is hidden with.
pub(crate) fn not_by_link(source: &str, reference: &str) -> String {
    format!("({source}.fields -> {reference}.field -> 'target_item') IS NULL")
}

/// The longest field name a row holds (`item_reference.field`). A declared
/// field's name is shorter; an undeclared key that is longer names nothing.
const FIELD_MAX: usize = 64;

/// Everything one field map refers to: what [`write()`] makes a holder's rows
/// from, and what a writer compares to know whether they changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Held {
    /// What its `RecordReference`, `Link` and `File` fields name ([`references_in`]).
    named: BTreeSet<Reference>,
    /// `(field, storage URI)` of each file whose path a field's text embeds.
    embedded: BTreeSet<(String, String)>,
    /// `(field, id)` of each uuid written anywhere in the value of a field of
    /// `named` or `embedded`: whether a use names the media item itself, not
    /// only its file ([`crate::aggregate::media_uses`]), turns on them.
    written: BTreeSet<Reference>,
}

impl Held {
    /// What `fields` hold, given the item type's field definitions.
    pub(crate) fn of(fields: &Value, definitions: &[FieldDefinition]) -> Self {
        let mut embedded = BTreeSet::new();
        for (field, value) in fields.as_object().into_iter().flatten() {
            if field.chars().count() <= FIELD_MAX {
                embedded.extend(
                    crate::content::file_refs::extract_file_uris(value)
                        .into_iter()
                        .map(|uri| (field.clone(), uri)),
                );
            }
        }
        let named = references_in(fields, definitions);
        let mut written = BTreeSet::new();
        let using: BTreeSet<&String> = named
            .iter()
            .map(|(field, _)| field)
            .chain(embedded.iter().map(|(field, _)| field))
            .collect();
        for field in using {
            if let Some(value) = fields.get(field) {
                uuids_written(value, &mut |id| {
                    written.insert((field.clone(), id));
                });
            }
        }
        Self {
            named,
            embedded,
            written,
        }
    }

    /// Whether it refers to nothing.
    pub(crate) fn is_empty(&self) -> bool {
        self.named.is_empty() && self.embedded.is_empty()
    }

    /// Whether it embeds a file's path in a text.
    pub(crate) fn embeds_files(&self) -> bool {
        !self.embedded.is_empty()
    }
}

/// The uuid the string `s` is, as the file rule reads it
/// (`access::files::names_uuid`): braces, hyphens, a URN prefix and white space
/// anywhere in it are left out. More forms than [`ids_in`] takes: a value the
/// rule would answer otherwise for must not pass as unchanged.
fn uuid_written(s: &str) -> Option<Uuid> {
    let s = s.trim();
    if s.chars().count() > crate::access::files::UUID_TEXT_MAX {
        return None;
    }
    let bare: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '{' | '}' | '-'))
        .collect::<String>()
        .to_lowercase()
        .replace("urn:uuid:", "");
    // 32 digits: the one form left.
    (bare.len() == 32)
        .then(|| bare.parse::<Uuid>().ok())
        .flatten()
}

/// Call `found` with every string of `value`, at any depth, that is a uuid.
fn uuids_written(value: &Value, found: &mut impl FnMut(Uuid)) {
    match value {
        Value::String(s) => {
            if let Some(id) = uuid_written(s) {
                found(id);
            }
        }
        Value::Array(values) => values.iter().for_each(|v| uuids_written(v, found)),
        Value::Object(map) => map.values().for_each(|v| uuids_written(v, found)),
        _ => {}
    }
}

/// Make the rows of `source` for one stage exactly what `held` names, in one
/// statement on `conn`: insert the new ones, delete the gone ones, and set
/// `source_live_published` on the rest. `stage` is the open stage revision's
/// stage; `None` is the item row's own (its `stage_id`).
///
/// A value of one of `file_fields` is a file id: it names the media item that
/// owns the file (a file of the source's site only), as an embedded path does,
/// and a file no media item owns names nothing. A reference to the source itself (a media item's own
/// file), or to an id that is not an item of the source's site, writes no
/// row.
///
/// A row that shows its target's file to every visitor is marked, and the
/// target's count moves with the marks in a second statement
/// ([`crate::aggregate::media_uses`]): the caller holds the source's row lock,
/// and, for the row's own references, its type's (`media_uses::lock_types`).
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn write(
    conn: &mut PgConnection,
    source: Uuid,
    stage: Option<Uuid>,
    held: &Held,
    file_fields: &[String],
) -> Result<()> {
    let (fields, targets): (Vec<&str>, Vec<Uuid>) =
        held.named.iter().map(|(f, id)| (f.as_str(), *id)).unzip();
    // An embedded path names a file by its storage key or, for a file under
    // its site's prefix, by its public path (`/files/{path}`, hosted tenancy S16).
    let (embedded_in, uris): (Vec<&str>, Vec<&str>) = held
        .embedded
        .iter()
        .map(|(f, uri)| (f.as_str(), uri.as_str()))
        .unzip();
    let public = crate::aggregate::media_uses::public_source("s");
    let named = crate::access::files::names_uuid("s.fields -> w.field", "t.id");
    let moved: Vec<(Uuid, i64, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH src AS ( \
             SELECT s.id, s.tenant_id, COALESCE($2, s.stage_id) AS stage_id, s.fields, \
                    ($2::uuid IS NULL AND s.stage_id = $5 AND s.status = 1) AS published, \
                    ($2::uuid IS NULL AND {public}) AS public \
             FROM item s WHERE s.id = $1), \
         wanted AS ( \
             SELECT DISTINCT w.field, t.id AS target_id, s.id AS source_id, s.stage_id, \
                    s.published, s.tenant_id, \
                    CASE WHEN s.public THEN NOT {named} ELSE FALSE END AS public_use \
             FROM src s \
             CROSS JOIN LATERAL ( \
                 SELECT n.field, CASE WHEN n.field = ANY($6) \
                     THEN (SELECT f.media_id FROM file_managed f \
                           WHERE f.id = n.target_id AND f.tenant_id = s.tenant_id) \
                     ELSE n.target_id END AS target_id \
                 FROM unnest($3::text[], $4::uuid[]) AS n(field, target_id) \
                 UNION ALL \
                 SELECT e.field, f.media_id \
                 FROM unnest($7::text[], $8::text[]) AS e(field, uri) \
                 JOIN file_managed f ON (f.uri = e.uri \
                     OR f.public_path = '/files/' || substr(e.uri, 9)) \
                     AND f.tenant_id = s.tenant_id \
             ) AS w(field, target_id) \
             JOIN item t ON t.id = w.target_id AND t.tenant_id = s.tenant_id \
             WHERE t.id <> s.id), \
         gone AS ( \
             DELETE FROM item_reference r USING src s \
             WHERE r.source_id = s.id AND r.stage_id = s.stage_id \
               AND r.tenant_id = s.tenant_id \
               AND NOT EXISTS (SELECT 1 FROM wanted w \
                               WHERE w.field = r.field AND w.target_id = r.target_id) \
             RETURNING r.target_id, r.public_use), \
         was AS ( \
             SELECT r.target_id, r.field, r.public_use FROM item_reference r \
             JOIN src s ON r.source_id = s.id AND r.stage_id = s.stage_id), \
         put AS ( \
             INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                         source_live_published, tenant_id, public_use) \
             SELECT target_id, source_id, field, stage_id, published, tenant_id, public_use \
             FROM wanted \
             ON CONFLICT (target_id, source_id, field, stage_id) DO UPDATE \
                 SET source_live_published = EXCLUDED.source_live_published, \
                     public_use = EXCLUDED.public_use \
                 WHERE (item_reference.source_live_published, item_reference.public_use) \
                       IS DISTINCT FROM (EXCLUDED.source_live_published, EXCLUDED.public_use) \
             RETURNING target_id, field, public_use, xmax = 0 AS inserted) \
         SELECT target_id, CASE WHEN public_use THEN -1 ELSE 0 END::bigint, -1::bigint \
         FROM gone \
         UNION ALL \
         SELECT p.target_id, \
                CASE WHEN p.public_use = COALESCE(w.public_use, FALSE) THEN 0 \
                     WHEN p.public_use THEN 1 ELSE -1 END::bigint, \
                CASE WHEN p.inserted THEN 1 ELSE 0 END::bigint \
         FROM put p \
         LEFT JOIN was w ON w.target_id = p.target_id AND w.field = p.field \
         WHERE p.inserted OR p.public_use <> COALESCE(w.public_use, FALSE)",
    )))
    .bind(source)
    .bind(stage)
    .bind(&fields)
    .bind(&targets)
    .bind(LIVE_STAGE_ID)
    .bind(file_fields)
    .bind(&embedded_in)
    .bind(&uris)
    .fetch_all(&mut *conn)
    .await
    .context("failed to write the item's references")?;
    crate::aggregate::media_uses::apply_counts(conn, &moved).await
}

/// Move the rows items `sources` hold on stage `from` to stage `to`, as their
/// rows move (a publish of items made in a stage, a workflow move), with
/// `source_live_published` from each item as it is now. A row `to` already
/// has is kept and updated. The items' public uses are marked and counted again
/// ([`crate::aggregate::media_uses`]).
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
    let gone: Vec<(Uuid, i64, i64)> = sqlx::query_as(
        "WITH moved AS ( \
             DELETE FROM item_reference WHERE source_id = ANY($1) AND stage_id = $2 \
             RETURNING target_id, source_id, field, tenant_id, public_use), \
         put AS ( \
         INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                     source_live_published, tenant_id) \
         SELECT m.target_id, m.source_id, m.field, $3, \
                ($3 = $4 AND i.stage_id = $4 AND i.status = 1), m.tenant_id \
         FROM moved m JOIN item i ON i.id = m.source_id AND i.tenant_id = m.tenant_id \
         ON CONFLICT (target_id, source_id, field, stage_id) DO UPDATE \
             SET source_live_published = EXCLUDED.source_live_published \
         RETURNING target_id, xmax = 0 AS inserted) \
         SELECT target_id, CASE WHEN public_use THEN -1 ELSE 0 END::bigint, -1::bigint \
         FROM moved \
         UNION ALL \
         SELECT target_id, 0::bigint, 1::bigint FROM put WHERE inserted",
    )
    .bind(sources)
    .bind(from)
    .bind(to)
    .bind(LIVE_STAGE_ID)
    .fetch_all(&mut *conn)
    .await
    .context("failed to move the items' references")?;
    crate::aggregate::media_uses::apply_counts(conn, &gone).await?;
    crate::aggregate::media_uses::sync(conn, sources).await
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
    let gone: Vec<(Uuid, i64, i64)> = sqlx::query_as(
        "DELETE FROM item_reference WHERE source_id = ANY($1) AND stage_id = $2 \
         RETURNING target_id, CASE WHEN public_use THEN -1 ELSE 0 END::bigint, -1::bigint",
    )
    .bind(sources)
    .bind(stage)
    .fetch_all(&mut *conn)
    .await
    .context("failed to delete a stage's references")?;
    crate::aggregate::media_uses::apply_counts(conn, &gone).await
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

/// What one item holds, read by [`holders`]: its row's references and those of
/// each stage it has an open revision on.
struct Holder {
    id: Uuid,
    /// The `File` fields of its type.
    files: Vec<String>,
    /// The row's (`None`), then each open stage revision's, by its stage.
    versions: Vec<(Option<Uuid>, Held)>,
}

/// What items `ids` hold, with the field definitions of each one's own site.
/// The items' rows are locked first, a translation after its original
/// (`stage::hosted`). A translation's fields are its original's, so it is read
/// by the original's type. With `reference_types_only`, an item whose type has
/// no field that names items and whose text embeds no file is left out.
async fn holders(
    conn: &mut PgConnection,
    ids: &[Uuid],
    reference_types_only: bool,
) -> Result<Vec<Holder>> {
    let items: Vec<(Uuid, String, Value, Uuid)> = sqlx::query_as(
        "SELECT i.id, COALESCE(o.type, i.type), i.fields, i.tenant_id FROM item i \
         LEFT JOIN item o ON o.id = i.host_id AND i.kind = 8 \
         WHERE i.id = ANY($1) ORDER BY i.kind = 8, i.id FOR UPDATE OF i",
    )
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the items to rewrite")?;
    let mut definitions: HashMap<(Uuid, String), Vec<FieldDefinition>> = HashMap::new();
    for (_, item_type, _, tenant) in &items {
        if let std::collections::hash_map::Entry::Vacant(slot) =
            definitions.entry((*tenant, item_type.clone()))
        {
            slot.insert(
                crate::content::file_refs::load_field_definitions_on(conn, item_type, *tenant)
                    .await?,
            );
        }
    }
    let items: Vec<&(Uuid, String, Value, Uuid)> = items
        .iter()
        .filter(|(_, item_type, fields, tenant)| {
            !reference_types_only
                || has_reference_fields(&definitions[&(*tenant, item_type.clone())])
                || Held::of(fields, &[]).embeds_files()
        })
        .collect();
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = items.iter().map(|i| i.0).collect();
    let mut pending: HashMap<Uuid, Vec<(Uuid, Value)>> = HashMap::new();
    let revisions: Vec<(Uuid, Uuid, Value)> = sqlx::query_as(
        "SELECT p.item_id, p.stage_id, r.fields FROM stage_item_revision p \
         JOIN item_revision r ON r.id = p.revision_id WHERE p.item_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the items' stage revisions")?;
    for (item, stage, fields) in revisions {
        pending.entry(item).or_default().push((stage, fields));
    }
    Ok(items
        .into_iter()
        .map(|(id, item_type, fields, tenant)| {
            let defs = &definitions[&(*tenant, item_type.clone())];
            let mut versions = vec![(None, Held::of(fields, defs))];
            for (stage, fields) in pending.remove(id).unwrap_or_default() {
                versions.push((Some(stage), Held::of(&fields, defs)));
            }
            Holder {
                id: *id,
                files: file_fields(defs),
                versions,
            }
        })
        .collect())
}

/// Rewrite the `item_reference` rows of items `ids`, inside the caller's
/// transaction on `conn`: each item's row references and each open stage
/// revision's, with the field definitions of its own site, and none on a
/// stage it has no open revision on. The items' rows are locked first.
/// With `reference_types_only`, an item whose type has no field that names
/// items and whose text embeds no file is left as it is (an import's second pass); otherwise its rows are
/// rewritten too, so the rows of a field that no longer names items go.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn rewrite(
    conn: &mut PgConnection,
    ids: &[Uuid],
    reference_types_only: bool,
) -> Result<()> {
    let holders = holders(conn, ids, reference_types_only).await?;
    if !holders.is_empty() {
        let ids: Vec<Uuid> = holders.iter().map(|h| h.id).collect();
        crate::aggregate::media_uses::lock_types(conn, &ids).await?;
    }
    for holder in holders {
        // Rows of a stage the item has no open revision on go.
        let stages: Vec<Uuid> = holder.versions.iter().filter_map(|(s, _)| *s).collect();
        let gone: Vec<(Uuid, i64, i64)> = sqlx::query_as(
            "WITH gone AS (DELETE FROM item_reference r USING item i \
                 WHERE r.source_id = $1 AND i.id = r.source_id \
                   AND r.stage_id <> i.stage_id AND NOT r.stage_id = ANY($2) \
                 RETURNING r.target_id, r.public_use) \
             SELECT target_id, CASE WHEN public_use THEN -1 ELSE 0 END::bigint, -1::bigint \
             FROM gone",
        )
        .bind(holder.id)
        .bind(&stages)
        .fetch_all(&mut *conn)
        .await
        .context("failed to delete the item's stale references")?;
        crate::aggregate::media_uses::apply_counts(conn, &gone).await?;
        for (stage, held) in &holder.versions {
            write(conn, holder.id, *stage, held, &holder.files).await?;
        }
    }
    Ok(())
}

/// The values of the item row `item` name the file row `file`, by its id or its
/// address, as SQL: which of the files of a media item it uses (a media item
/// also owns the files of its earlier revisions). As `file_refs` reads them: the
/// id in any form a uuid is written in, and the whole of the path after
/// `local://` or `/files/`, so a path another one begins with, or ends with, is
/// not named by it. The path is the file's storage key or, for a file a site
/// serves at another address, its public path (hosted tenancy S16). Constant
/// SQL.
pub(crate) fn names_file(item: &str, file: &str) -> String {
    let named_at = |path: &str| {
        format!(
            "CASE WHEN strpos({item}.fields::text, {path}) > 0 \
                  AND {path} ~ '^[A-Za-z0-9/_.~-]+$' \
              THEN {item}.fields::text ~ ('(local://|/files/)' || replace({path}, '.', '\\.') \
                                          || '([^A-Za-z0-9/_.~-]|$)') \
              ELSE FALSE END"
        )
    };
    let key = named_at(&format!("substr({file}.uri, length('local://') + 1)"));
    let public = named_at(&format!(
        "substr({file}.public_path, length('/files/') + 1)"
    ));
    format!(
        "({by_id} OR {key} OR ({file}.public_path IS NOT NULL AND {public}))",
        by_id = crate::access::files::names_uuid(&format!("{item}.fields"), &format!("{file}.id")),
    )
}

/// The `FROM` and `WHERE` of the files `f` the item row `item` uses now, on its
/// own stage, or holds as their media item, as SQL. Constant SQL.
pub(crate) fn files_of(item: &str) -> String {
    format!(
        "FROM (SELECT {item}.id AS media UNION SELECT fu.target_id FROM item_reference fu \
               WHERE fu.source_id = {item}.id AND fu.stage_id = {item}.stage_id) fm \
         JOIN file_managed f ON f.media_id = fm.media AND f.tenant_id = {item}.tenant_id \
         WHERE {}",
        names_file(item, "f")
    )
}

/// Write again the references of the items `ids` a run of writes stored
/// (an import), [`REBUILD_BATCH`] items per transaction, once all of them
/// are: a reference to an item the run stored later than its source writes
/// its row now. Only items of types with a field that names items are read
/// twice.
///
/// # Errors
///
/// A statement's failure.
pub async fn refresh(pool: &PgPool, ids: &[Uuid]) -> Result<()> {
    for chunk in ids.chunks(REBUILD_BATCH_SIZE) {
        let mut tx = pool.begin().await.context("failed to start a refresh")?;
        rewrite(&mut tx, chunk, true).await?;
        tx.commit().await.context("failed to commit a refresh")?;
    }
    Ok(())
}

/// [`REBUILD_BATCH`] as a slice length: how many items one [`rewrite`]
/// reads at most.
pub(crate) const REBUILD_BATCH_SIZE: usize = 1_000;

/// Rewrite the `item_reference` rows of every item of the site `tenant`,
/// walking its items by id ([`REBUILD_BATCH`] per transaction, each item's
/// row locked while its rows are written): its row's references, and each
/// open stage revision's (`rewrite`). Idempotent; runs online, beside
/// writes.
///
/// # Errors
///
/// A statement's failure; the batches before it stay written.
pub async fn rebuild(pool: &PgPool, tenant: Uuid) -> Result<RebuildReport> {
    let mut report = RebuildReport::default();
    let mut after: Option<Uuid> = None;
    loop {
        let page: Vec<(Uuid, bool)> = sqlx::query_as(
            "SELECT id, kind = 8 FROM item WHERE tenant_id = $1 AND ($2::uuid IS NULL OR id > $2) \
             ORDER BY id LIMIT $3",
        )
        .bind(tenant)
        .bind(after)
        .bind(REBUILD_BATCH)
        .fetch_all(pool)
        .await
        .context("failed to read a batch of items")?;
        let Some((last, _)) = page.last().copied() else {
            break;
        };
        for ids in crate::stage::hosted::in_lock_order(&page) {
            let mut tx = pool
                .begin()
                .await
                .context("failed to start a rebuild batch")?;
            rewrite(&mut tx, &ids, false).await?;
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
        }
        after = Some(last);
    }
    Ok(report)
}

/// [`rebuild`] for the site named `machine_name`, or for every site (the
/// network's own site first) when `None`. Returns each site's machine name
/// with what was rebuilt on it.
///
/// # Errors
///
/// No site with the name, or a statement's failure.
pub async fn rebuild_sites(
    pool: &PgPool,
    machine_name: Option<&str>,
) -> Result<Vec<(String, RebuildReport)>> {
    use crate::models::tenant::DEFAULT_TENANT_ID;
    let sites: Vec<(Uuid, String)> = match machine_name {
        Some(name) => {
            let scope = crate::tenant_scope::of_site(pool, name).await?;
            vec![(scope.tenant, name.to_string())]
        }
        None => {
            sqlx::query_as("SELECT id, machine_name FROM tenant ORDER BY id <> $1, machine_name")
                .bind(DEFAULT_TENANT_ID)
                .fetch_all(pool)
                .await
                .context("failed to list the sites")?
        }
    };
    let mut reports = Vec::with_capacity(sites.len());
    for (tenant, name) in sites {
        let report = rebuild(pool, tenant)
            .await
            .with_context(|| format!("failed to rebuild the references of site '{name}'"))?;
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

    /// An id written beside a file's address changes what is held in every form
    /// the file rule reads one in, so a write that adds it is never taken for
    /// one that changes nothing.
    #[test]
    fn an_id_the_file_rule_reads_is_held_in_every_form() {
        let id = Uuid::now_v7();
        let (plain, bare) = (id.to_string(), id.simple().to_string());
        let held = |beside: &str| {
            let value = json!({ "field_plain": ["/files/a/b.png", beside] });
            Held::of(&value, &definitions())
        };
        let without = held("");
        for form in [
            plain.clone(),
            plain.to_uppercase(),
            bare.clone(),
            format!("{{{plain}}}"),
            format!("urn:uuid:{plain}"),
            format!("{} {}", &plain[..9], &plain[9..]),
            format!("\t{}\n{}", &bare[..5], &bare[5..]),
        ] {
            assert_ne!(held(&form), without, "{form:?}");
            assert_eq!(held(&form), held(&plain), "{form:?}");
        }
        for other in [
            "not an id".to_string(),
            format!("see {plain}"),
            "7".repeat(80),
        ] {
            assert_eq!(held(&other), without, "{other:?}");
        }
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
    fn a_path_in_any_text_is_held_under_its_field() {
        let held = Held::of(
            &json!({
                "field_plain": "<img src=\"/files/2026/12/a.png\"> /files/2026/12/a.png",
                "blocks": [{ "data": { "url": "local://b.pdf" } }],
                "n".repeat(FIELD_MAX + 1): "/files/c.png",
            }),
            &definitions(),
        );
        assert!(held.named.is_empty());
        assert_eq!(
            held.embedded,
            BTreeSet::from([
                ("blocks".to_string(), "local://b.pdf".to_string()),
                (
                    "field_plain".to_string(),
                    "local://2026/12/a.png".to_string()
                ),
            ])
        );
        assert!(held.embeds_files());
        assert!(Held::of(&json!({ "field_plain": "no path" }), &definitions()).is_empty());
        assert!(Held::of(&Value::Null, &definitions()).is_empty());
    }

    #[test]
    fn a_uuid_beside_a_files_path_is_a_change_of_what_is_held() {
        let id = Uuid::now_v7();
        let held = |also: Value| {
            Held::of(
                &json!({ "blocks": [{ "url": "/files/a.png" }, also],
                         "field_plain": id.to_string() }),
                &definitions(),
            )
        };
        let named = held(json!({ "media": format!(" {{{id}}} ") }));
        assert_eq!(
            named.written,
            BTreeSet::from([("blocks".to_string(), id)]),
            "a field that uses nothing is not read"
        );
        assert_ne!(named, held(json!("no id")));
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
