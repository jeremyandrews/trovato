//! FR-8 Story 3.5 — the file reference seam: which files an item's field
//! values reference, and the `file_reference` rows and promotion that follow.
//!
//! Items reference uploaded files in two ways:
//!
//! - a **File field** stores the bare `file_managed.id` uuid (a string, or an
//!   array of strings when the field's cardinality is not 1); only the item
//!   type's field definitions say which values those are;
//! - any string may embed the canonical `local://{path}` storage URI or the
//!   `/files/{path}` public URL (block-editor images, rich-text `<img src>`,
//!   page-builder content). Both forms carry the same `{path}`.
//!
//! [`extract_file_references`] collects both, and [`sync_item_file_references`]
//! is the one statement set every item write runs inside its own transaction:
//! replace the item's `file_reference` rows, then promote every referenced
//! `Temporary` file to `Permanent` so the temporary file cleanup cannot delete
//! it. `ItemService` create, update and revert, and config import, all call it.
//!
//! The string scan is shape-agnostic (it recurses through arbitrary nested
//! objects/arrays) and HTML-aware (it scans *within* each string, so an `<img
//! src="/files/…">` inside a body field is found). It indexes only the two
//! forms the application actually produces; a reference stored under a
//! non-default `FILES_URL` (e.g. an absolute CDN URL) is not matched here, and
//! such files are not served through this kernel's `/files/{path}` route
//! either, so there is no serve-path enforcement gap.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use sqlx::PgConnection;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use crate::file::FileStatus;

/// Characters permitted inside a file storage path. Scanning stops at the first
/// character outside this set — quotes, angle brackets, whitespace, JSON/HTML
/// punctuation — which cleanly bounds a URI embedded in markup or JSON.
fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '.' | '~')
}

/// Extract every `local://{path}` and `/files/{path}` reference from `s`,
/// pushing each as a normalized `local://{path}` URI into `out`.
fn scan_string(s: &str, out: &mut BTreeSet<String>) {
    for (marker, keep_prefix) in [("local://", true), ("/files/", false)] {
        let mut rest = s;
        while let Some(pos) = rest.find(marker) {
            let after = &rest[pos + marker.len()..];
            let path: String = after.chars().take_while(|c| is_path_char(*c)).collect();
            // Advance past this marker occurrence regardless of match outcome.
            rest = &after[path.len()..];
            if path.is_empty() || path.starts_with('/') || path.contains("..") {
                continue;
            }
            if keep_prefix {
                out.insert(format!("local://{path}"));
            } else {
                // `/files/{path}` public URL → the canonical storage URI.
                out.insert(format!("local://{path}"));
            }
        }
    }
}

fn walk(value: &serde_json::Value, out: &mut BTreeSet<String>) {
    match value {
        serde_json::Value::String(s) => scan_string(s, out),
        serde_json::Value::Array(arr) => arr.iter().for_each(|v| walk(v, out)),
        serde_json::Value::Object(map) => map.values().for_each(|v| walk(v, out)),
        _ => {}
    }
}

/// Return the distinct set of files referenced by an item's `fields`, as
/// normalized `local://{path}` URIs (sorted, deduplicated).
pub(crate) fn extract_file_uris(fields: &serde_json::Value) -> Vec<String> {
    let mut out = BTreeSet::new();
    walk(fields, &mut out);
    out.into_iter().collect()
}

/// The files an item's field values reference: storage URIs found in strings,
/// and `file_managed` ids held by File fields. Either may name a file that
/// does not exist; resolution against `file_managed` drops those.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FileReferences {
    /// `local://{path}` URIs, sorted and deduplicated.
    pub uris: Vec<String>,
    /// File field values, sorted and deduplicated.
    pub ids: Vec<Uuid>,
}

/// Every file `fields` references, given the item type's field definitions.
///
/// A File field's value is a uuid string, or an array of them; anything else
/// in a File field (an empty string, a stray object) names no file.
pub(crate) fn extract_file_references(
    fields: &serde_json::Value,
    definitions: &[FieldDefinition],
) -> FileReferences {
    FileReferences {
        uris: extract_file_uris(fields),
        ids: file_field_ids_in(fields, definitions),
    }
}

/// The file ids one File field's value holds, in the field's order and
/// without repeats: a uuid string, or an array of them. Anything else names
/// no file. What the reference index and a file lookup read.
pub(crate) fn file_field_ids(value: Option<&serde_json::Value>) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = Vec::new();
    for id in file_field_values(value) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// The file ids one File field's value holds, one per stored value, in the
/// field's order, repeats kept: what a page renders, a value at a time.
pub(crate) fn file_field_values(value: Option<&serde_json::Value>) -> Vec<Uuid> {
    uuid_values(value)
}

/// The uuids a reference field's value holds, one per stored value, in
/// order, repeats kept: a uuid string, or an array of them, each trimmed.
/// Anything else names nothing. File and `RecordReference` fields store their
/// targets the same way.
pub(crate) fn uuid_values(value: Option<&serde_json::Value>) -> Vec<Uuid> {
    let values: Vec<&serde_json::Value> = match value {
        Some(serde_json::Value::Array(values)) => values.iter().collect(),
        Some(value) => vec![value],
        None => Vec::new(),
    };
    values
        .into_iter()
        .filter_map(|v| v.as_str()?.trim().parse::<Uuid>().ok())
        .collect()
}

/// Every file id the File fields of `fields` name, sorted and without
/// repeats, given the item type's field definitions. Only File fields are
/// read: unlike [`extract_file_references`], no string is scanned for file
/// URIs, so a type with no File field costs nothing.
pub(crate) fn file_field_ids_in(
    fields: &serde_json::Value,
    definitions: &[FieldDefinition],
) -> Vec<Uuid> {
    let ids: BTreeSet<Uuid> = definitions
        .iter()
        .filter(|d| matches!(d.field_type, FieldType::File))
        .flat_map(|d| file_field_values(fields.get(&d.field_name)))
        .collect();
    ids.into_iter().collect()
}

/// The field definitions of `item_type`, read inside the caller's
/// transaction, as the request's site sees them (its own type of the name
/// first). A type with no row, or no parseable field list, has none, so
/// only the string scan applies to its items.
pub(crate) async fn load_field_definitions(
    conn: &mut PgConnection,
    item_type: &str,
) -> Result<Vec<FieldDefinition>> {
    load_field_definitions_on(conn, item_type, crate::tenant_scope::site_host_tenant()).await
}

/// [`load_field_definitions`] as the site `site` sees them (`None`: the
/// network's types only).
pub(crate) async fn load_field_definitions_on(
    conn: &mut PgConnection,
    item_type: &str,
    site: Option<Uuid>,
) -> Result<Vec<FieldDefinition>> {
    let raw: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT settings -> 'fields' FROM (\
                SELECT type, settings, 0 AS rank FROM site_item_type WHERE tenant_id = $2 \
                UNION ALL SELECT type, settings, 1 FROM item_type) t \
             WHERE type = $1 ORDER BY rank LIMIT 1",
    )
    .bind(item_type)
    .bind(site)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the item type's fields")?
    .flatten();
    Ok(parse_definitions(raw))
}

/// The field definitions of `item_type` as item `id`'s own site sees them,
/// whichever host the caller serves: a network host write to a site's item
/// judges it by the site's own type of the name. One statement.
pub(crate) async fn load_item_field_definitions(
    conn: &mut PgConnection,
    id: Uuid,
    item_type: &str,
) -> Result<Vec<FieldDefinition>> {
    let raw: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT settings -> 'fields' FROM (\
                SELECT type, settings, 0 AS rank FROM site_item_type \
                WHERE tenant_id = (SELECT NULLIF(tenant_id, $3) FROM item WHERE id = $2) \
                UNION ALL SELECT type, settings, 1 FROM item_type) t \
             WHERE type = $1 ORDER BY rank LIMIT 1",
    )
    .bind(item_type)
    .bind(id)
    .bind(crate::models::tenant::DEFAULT_TENANT_ID)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the item type's fields")?
    .flatten();
    Ok(parse_definitions(raw))
}

/// The definitions a type's stored `fields` list holds; none when it is no
/// list, and an entry that does not parse is skipped.
fn parse_definitions(raw: Option<serde_json::Value>) -> Vec<FieldDefinition> {
    match raw {
        Some(serde_json::Value::Array(defs)) => defs
            .into_iter()
            .filter_map(|d| serde_json::from_value(d).ok())
            .collect(),
        _ => Vec::new(),
    }
}

/// The field definitions of `item_type` with its rules across fields (field
/// anchored ones lifted) and title constraints, read in one statement inside
/// the caller's transaction: what a write of one of its items is judged
/// against. A type with no row has none of either. With them, the type's
/// `settings.media` when it is a media type ([`crate::content::media`]),
/// read in the same statement.
pub(crate) async fn load_type_checks(
    conn: &mut PgConnection,
    item_type: &str,
) -> Result<(
    Vec<FieldDefinition>,
    crate::content::rules::TypeRules,
    Option<crate::content::media::MediaTypeSettings>,
    Option<String>,
)> {
    type Row = (
        Option<serde_json::Value>,
        Option<serde_json::Value>,
        Option<serde_json::Value>,
        Option<String>,
        Option<serde_json::Value>,
        String,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT settings -> 'fields', settings -> 'rules', settings -> 'title_constraints', \
                title_label, media, kind FROM (\
                SELECT type, settings, title_label, NULL::jsonb AS media, 'content' AS kind, 0 AS rank \
                FROM site_item_type WHERE tenant_id = $2 \
                UNION ALL SELECT type, settings, title_label, \
                       CASE WHEN kind = $3 THEN COALESCE(settings -> 'media', '{}'::jsonb) END, kind, 1 \
                FROM item_type) t \
             WHERE type = $1 ORDER BY rank LIMIT 1",
    )
    .bind(item_type)
    .bind(crate::tenant_scope::site_host_tenant())
    .bind(crate::content::kind::MEDIA_KIND)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the item type's fields and rules")?;
    let Some((fields, rules, title_constraints, title_label, media, kind)) = row else {
        return Ok((
            Vec::new(),
            crate::content::rules::TypeRules::default(),
            None,
            None,
        ));
    };
    let media = media.map(crate::content::media::settings_or_empty);
    let definitions: Vec<FieldDefinition> = match fields {
        Some(serde_json::Value::Array(defs)) => defs
            .into_iter()
            .filter_map(|d| serde_json::from_value(d).ok())
            .collect(),
        _ => Vec::new(),
    };
    let mut settings = serde_json::Map::new();
    if let Some(rules) = rules {
        settings.insert("rules".to_string(), rules);
    }
    if let Some(title) = title_constraints {
        settings.insert("title_constraints".to_string(), title);
    }
    let type_rules = crate::content::rules::TypeRules::from_settings(
        item_type,
        &serde_json::Value::Object(settings),
        &definitions,
        title_label.as_deref(),
    );
    Ok((definitions, type_rules, media, Some(kind)))
}

/// The `/files/...` addresses `uris` (the URIs a write names) are, as
/// `file_managed.public_path` holds them: a text names a site's file by the
/// address it is served at (hosted tenancy S16), and both the write's file
/// check and [`sync_item_file_references`] match a file by it.
pub(crate) fn public_addresses(uris: &[String]) -> Vec<String> {
    uris.iter()
        .map(|uri| crate::file::prefix::public_path_of(uri.strip_prefix("local://").unwrap_or(uri)))
        .collect()
}

/// Rebuild `item_id`'s `file_reference` rows from `refs` and promote every file
/// the item now references out of `Temporary`, on the caller's connection, so
/// it commits or rolls back with the item write it belongs to.
///
/// Three statements whatever the number of files: delete the rows of files the
/// item no longer names, insert one per managed file matching a URI or an id,
/// promote the referenced temporary files.
///
/// The insert locks each file the item takes that no media item owns, as
/// [`crate::content::media::adopt_files`] does before it gives a file one. So
/// of a write that takes a file in its text and one that gives the same file
/// its media item, the second to come waits for the first: either the file's
/// owner is read by the write's own references, or the write's row here is read
/// by the adoption. A file the item already had is not locked: its row here is
/// one the adoption reads, and it then waits for the item's own row, which this
/// write holds.
pub(crate) async fn sync_item_file_references(
    conn: &mut PgConnection,
    item_id: Uuid,
    refs: &FileReferences,
) -> Result<()> {
    sqlx::query(
        "DELETE FROM file_reference fr WHERE fr.item_id = $1 AND NOT EXISTS ( \
             SELECT 1 FROM file_managed f WHERE f.id = fr.file_id \
             AND (f.uri = ANY($2) OR f.id = ANY($3)) AND f.tenant_id = fr.tenant_id)",
    )
    .bind(item_id)
    .bind(&refs.uris)
    .bind(&refs.ids)
    .execute(&mut *conn)
    .await
    .context("failed to clear file references")?;
    if refs.uris.is_empty() && refs.ids.is_empty() {
        return Ok(());
    }
    // The item's own site, not the request's: a stage published from the
    // network host, config import and the CLI all write items of any site.
    // A file of another site than the item's is skipped, as a file that does
    // not exist is. An address names a file by its storage key or, for a
    // file stored under its site's prefix, by its public path (S16).
    let addresses = public_addresses(&refs.uris);
    sqlx::query(
        "WITH named AS MATERIALIZED ( \
             SELECT f.id, i.tenant_id, f.media_id FROM file_managed f JOIN item i ON i.id = $1 \
             WHERE (f.uri = ANY($2) OR f.id = ANY($3) OR f.public_path = ANY($4)) \
             AND f.tenant_id = i.tenant_id \
             AND NOT EXISTS (SELECT 1 FROM file_reference fr \
                             WHERE fr.file_id = f.id AND fr.item_id = $1)), \
         locked AS MATERIALIZED ( \
             SELECT f.id FROM file_managed f \
             WHERE f.id IN (SELECT id FROM named WHERE media_id IS NULL) \
             ORDER BY f.id FOR NO KEY UPDATE) \
         INSERT INTO file_reference (file_id, item_id, tenant_id) \
         SELECT n.id, $1, n.tenant_id FROM named n \
         WHERE (SELECT count(*) FROM locked) >= 0 \
         ON CONFLICT DO NOTHING",
    )
    .bind(item_id)
    .bind(&refs.uris)
    .bind(&refs.ids)
    .bind(&addresses)
    .execute(&mut *conn)
    .await
    .context("failed to insert file references")?;
    sqlx::query(
        "UPDATE file_managed SET status = $2, changed = EXTRACT(EPOCH FROM NOW())::bigint \
         WHERE id IN (SELECT file_id FROM file_reference WHERE item_id = $1) AND status = $3",
    )
    .bind(item_id)
    .bind(FileStatus::Permanent as i16)
    .bind(FileStatus::Temporary as i16)
    .execute(&mut *conn)
    .await
    .context("failed to promote referenced files")?;
    Ok(())
}

/// Load `item_type`'s field definitions, extract what `fields` references and
/// sync it, all on `conn`: the whole seam for a writer that has not already
/// extracted the references (config import). Returns what it found.
pub(crate) async fn sync_item_file_references_for(
    conn: &mut PgConnection,
    item_id: Uuid,
    item_type: &str,
    fields: &serde_json::Value,
) -> Result<FileReferences> {
    let definitions = load_field_definitions(conn, item_type).await?;
    let refs = extract_file_references(fields, &definitions);
    sync_item_file_references(conn, item_id, &refs).await?;
    Ok(refs)
}

/// Remove stored references to files whose bytes are being erased. Resolve
/// bare UUIDs only in File fields. Embedded links use the same path grammar
/// as the reference index, including its endpoint at HTML punctuation.
pub(crate) fn remove_erased_references(
    fields: &mut serde_json::Value,
    definitions: &[FieldDefinition],
    ids: &[Uuid],
    uris: &BTreeSet<String>,
) {
    fn clean(value: &mut serde_json::Value, uris: &BTreeSet<String>) {
        match value {
            serde_json::Value::Object(map) => map.values_mut().for_each(|v| clean(v, uris)),
            serde_json::Value::Array(array) => array.iter_mut().for_each(|v| clean(v, uris)),
            serde_json::Value::String(text) => {
                for marker in ["local://", "/files/"] {
                    let mut pos = 0;
                    while let Some(offset) = text[pos..].find(marker) {
                        let start = pos + offset;
                        let path_start = start + marker.len();
                        let len = text[path_start..]
                            .chars()
                            .take_while(|c| is_path_char(*c))
                            .count();
                        let end = path_start + len;
                        if uris.contains(&format!("local://{}", &text[path_start..end])) {
                            text.replace_range(start..end, "");
                            pos = start;
                        } else {
                            pos = end;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    clean(fields, uris);
    let Some(map) = fields.as_object_mut() else {
        return;
    };
    for definition in definitions
        .iter()
        .filter(|d| matches!(d.field_type, FieldType::File))
    {
        let Some(value) = map.get_mut(&definition.field_name) else {
            continue;
        };
        let erased = |v: &serde_json::Value| {
            v.as_str()
                .and_then(|v| v.trim().parse::<Uuid>().ok())
                .is_some_and(|id| ids.contains(&id))
        };
        if let Some(array) = value.as_array_mut() {
            array.retain(|v| !erased(v));
        } else if erased(value) {
            map.remove(&definition.field_name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_local_uri_from_file_field() {
        let fields = serde_json::json!({
            "field_attachment": { "uri": "local://tenant/2026/02/abc123_report.pdf" }
        });
        assert_eq!(
            extract_file_uris(&fields),
            vec!["local://tenant/2026/02/abc123_report.pdf".to_string()]
        );
    }

    #[test]
    fn extracts_public_url_from_html_body() {
        let fields = serde_json::json!({
            "field_body": {
                "value": "<p>see <img src=\"/files/2026/02/def456_photo.jpg\" alt=\"x\"></p>"
            }
        });
        assert_eq!(
            extract_file_uris(&fields),
            vec!["local://2026/02/def456_photo.jpg".to_string()]
        );
    }

    #[test]
    fn recurses_arrays_and_blocks_and_dedupes() {
        let fields = serde_json::json!({
            "blocks": [
                { "type": "image", "data": { "file": { "url": "/files/2026/02/a_1.png" } } },
                { "type": "image", "data": { "file": { "url": "/files/2026/02/a_1.png" } } },
                { "type": "gallery", "images": [
                    "local://2026/02/b_2.png",
                    "/files/2026/03/c_3.png"
                ]}
            ]
        });
        assert_eq!(
            extract_file_uris(&fields),
            vec![
                "local://2026/02/a_1.png".to_string(),
                "local://2026/02/b_2.png".to_string(),
                "local://2026/03/c_3.png".to_string(),
            ]
        );
    }

    #[test]
    fn ignores_traversal_and_non_file_strings() {
        let fields = serde_json::json!({
            "a": "just some text with no files",
            "b": "https://example.com/page",
            "c": "local://../etc/passwd",
            "d": "/files/../secret",
        });
        assert!(extract_file_uris(&fields).is_empty());
    }

    #[test]
    fn file_field_uuids_are_collected_single_and_array() {
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let mut gallery = FieldDefinition::new("field_gallery", FieldType::File);
        gallery.cardinality = -1;
        let defs = vec![
            FieldDefinition::new("field_logo", FieldType::File),
            gallery,
            FieldDefinition::new("field_note", FieldType::Text { max_length: None }),
        ];
        let fields = serde_json::json!({
            "field_logo": a.to_string(),
            "field_gallery": [b.to_string(), "", a.to_string()],
            // Not a File field: a uuid here is just text.
            "field_note": Uuid::now_v7().to_string(),
        });
        let refs = extract_file_references(&fields, &defs);
        let mut expected = vec![a, b];
        expected.sort();
        assert_eq!(refs.ids, expected);
        assert!(refs.uris.is_empty());
    }

    #[test]
    fn a_page_reads_file_ids_from_file_fields_only() {
        let a = Uuid::now_v7();
        let defs = vec![
            FieldDefinition::new("field_logo", FieldType::File),
            FieldDefinition::new("field_body", FieldType::TextLong),
        ];
        let fields = serde_json::json!({
            "field_logo": a.to_string(),
            "field_body": {"value": "<img src=\"/files/2026/01/x.png\"> local://2026/01/y.pdf"},
        });
        assert_eq!(file_field_ids_in(&fields, &defs), vec![a]);
        let text_only = vec![FieldDefinition::new("field_body", FieldType::TextLong)];
        assert!(file_field_ids_in(&fields, &text_only).is_empty());
    }

    #[test]
    fn a_field_value_named_twice_is_kept_twice_for_rendering() {
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let value = serde_json::json!([a.to_string(), b.to_string(), "", a.to_string()]);
        assert_eq!(file_field_values(Some(&value)), vec![a, b, a]);
        assert_eq!(file_field_ids(Some(&value)), vec![a, b]);
    }

    #[test]
    fn empty_or_scalar_fields_yield_nothing() {
        assert!(extract_file_uris(&serde_json::json!({})).is_empty());
        assert!(extract_file_uris(&serde_json::Value::Null).is_empty());
        assert!(extract_file_uris(&serde_json::json!(42)).is_empty());
    }
}
