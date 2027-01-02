//! FR-8 Story 3.5 — the file reference seam: which files an item's field
//! values reference.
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
//! [`extract_file_references`] collects both. Every item write gives the ones
//! no media item owns an owner ([`crate::content::media::adopt_files`]), which
//! also makes a temporary upload permanent, and records the use of that owner
//! in the reference index ([`crate::content::references`]).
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
/// without repeats ([`distinct_uuids`]). What the reference index and a file
/// lookup read.
pub(crate) fn file_field_ids(value: Option<&serde_json::Value>) -> Vec<Uuid> {
    distinct_uuids(value)
}

/// The uuids a reference field's value holds ([`uuid_values`]), each once, in
/// order. A field may hold any number of them, so the time taken grows with it.
pub(crate) fn distinct_uuids(value: Option<&serde_json::Value>) -> Vec<Uuid> {
    let mut ids = uuid_values(value);
    let mut seen = std::collections::HashSet::with_capacity(ids.len());
    ids.retain(|id| seen.insert(*id));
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

/// Whether `field` is a `File` field. The one place the kernel asks: `File` is
/// deprecated for new fields (use `Media`), and its values are read, served and
/// drawn as ever for all of 1.x.
#[allow(deprecated)]
pub(crate) fn is_file_field(field: &FieldDefinition) -> bool {
    matches!(field.field_type, FieldType::File)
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
        .filter(|d| is_file_field(d))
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
    load_field_definitions_on(conn, item_type, crate::tenant_scope::write_tenant()).await
}

/// [`load_field_definitions`] as the site `site` sees them.
pub(crate) async fn load_field_definitions_on(
    conn: &mut PgConnection,
    item_type: &str,
    site: Uuid,
) -> Result<Vec<FieldDefinition>> {
    let raw: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('fields', settings -> 'fields', 'tile', settings -> 'tile') \
             FROM item_type_of($1, $2)",
    )
    .bind(site)
    .bind(item_type)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the item type's fields")?
    .flatten();
    Ok(parse_definitions(raw))
}

/// The field definitions of `item_type` as item `id`'s own site sees them,
/// whichever host the caller serves: a network host write to a site's item
/// judges it by the site's own type of the name. A field being checked reads as unique
/// ([`super::unique_check`]). One statement.
pub(crate) async fn load_item_field_definitions(
    conn: &mut PgConnection,
    id: Uuid,
    item_type: &str,
) -> Result<Vec<FieldDefinition>> {
    let asked = super::unique_check::asked_sql("t.own", "it.tenant_id");
    let row: Option<(Option<serde_json::Value>, Option<serde_json::Value>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT jsonb_build_object('fields', t.settings -> 'fields', \
                                       'tile', t.settings -> 'tile'), {asked} \
             FROM (SELECT (SELECT tenant_id FROM item WHERE id = $2) AS tenant_id) it, \
                  LATERAL item_type_of(it.tenant_id, $1) t"
        )))
        .bind(item_type)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to read the item type's fields")?;
    let (raw, asked) = row.unwrap_or_default();
    let mut definitions = parse_definitions(raw);
    super::unique_check::asked_of(&mut definitions, asked);
    Ok(definitions)
}

/// [`load_item_field_definitions`], with the item row's kind (`item.kind`)
/// read in the same statement, from one read of the row: content when there
/// is no such row. A write of a tag row runs its parent effects by it (BG11
/// part 12) with no statement more for any other kind. So are the checks that run for the
/// type: the names of the fields being checked come with the definitions, which read them
/// as unique.
pub(crate) async fn load_item_field_definitions_and_kind(
    conn: &mut PgConnection,
    id: Uuid,
    item_type: &str,
) -> Result<(
    Vec<FieldDefinition>,
    i16,
    std::collections::BTreeSet<String>,
)> {
    type Row = (
        Option<serde_json::Value>,
        Option<serde_json::Value>,
        Option<i16>,
    );
    let asked = super::unique_check::asked_sql("t.own", "it.tenant_id");
    let (raw, asked, kind): Row = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH it AS MATERIALIZED (SELECT kind, tenant_id FROM item WHERE id = $2) \
         SELECT jsonb_build_object('fields', t.settings -> 'fields', 'tile', t.settings -> 'tile'), \
                {asked}, it.kind \
         FROM (SELECT (SELECT kind FROM it) AS kind, (SELECT tenant_id FROM it) AS tenant_id) it \
         LEFT JOIN LATERAL item_type_of(it.tenant_id, $1) t ON TRUE"
    )))
    .bind(item_type)
    .bind(id)
    .fetch_one(&mut *conn)
    .await
    .context("failed to read the item type's fields")?;
    let mut definitions = parse_definitions(raw);
    let checked = super::unique_check::asked_of(&mut definitions, asked);
    Ok((
        definitions,
        kind.unwrap_or(crate::content::kind::CONTENT_CODE),
        checked,
    ))
}

/// The definitions the `fields` list of a type's stored `settings` holds; none
/// when it is no list, and an entry that does not parse is skipped.
fn parse_definitions(settings: Option<serde_json::Value>) -> Vec<FieldDefinition> {
    settings
        .as_ref()
        .map(super::type_registry::definitions_of)
        .unwrap_or_default()
}

/// The field definitions of `item_type` with its rules across fields (field
/// anchored ones lifted) and title constraints, read in one statement inside
/// the caller's transaction: what a write of one of its items is judged
/// against. A type with no row has none of either. With them, the type's
/// `settings.media` when it is a media type ([`crate::content::media`]),
/// read in the same statement. The type is the one the site of the stored item
/// `item` has, or the request's site when there is none.
pub(crate) async fn load_type_checks(
    conn: &mut PgConnection,
    item_type: &str,
    item: Option<Uuid>,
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
                title_label, CASE WHEN kind = $3 THEN COALESCE(settings -> 'media', '{}'::jsonb) END, \
                kind \
         FROM item_type_of(COALESCE((SELECT tenant_id FROM item WHERE id = $4), $1), $2)",
    )
    .bind(crate::tenant_scope::write_tenant())
    .bind(item_type)
    .bind(crate::content::kind::MEDIA_KIND)
    .bind(item)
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
    let mut definitions: Vec<FieldDefinition> = match fields {
        Some(serde_json::Value::Array(defs)) => defs
            .into_iter()
            .filter_map(|d| serde_json::from_value(d).ok())
            .collect(),
        _ => Vec::new(),
    };
    if kind == crate::content::kind::MENU_LINK_KIND {
        super::menu_link_kind::take_menu_addresses(&mut definitions);
    }
    let mut settings = serde_json::Map::new();
    if let Some(rules) = rules {
        settings.insert("rules".to_string(), rules);
    }
    if let Some(title) = title_constraints {
        settings.insert("title_constraints".to_string(), title);
    }
    let mut type_rules = crate::content::rules::TypeRules::from_settings(
        item_type,
        &serde_json::Value::Object(settings),
        &definitions,
        title_label.as_deref(),
    );
    type_rules.kinds_kept = kind == crate::content::kind::COMMENT_KIND;
    Ok((definitions, type_rules, media, Some(kind)))
}

/// The `/files/...` addresses `uris` (the URIs a write names) are, as
/// `file_managed.public_path` holds them: a text names a site's file by the
/// address it is served at (hosted tenancy S16), and both the write's file
/// check and the media items it adopts (`media::adopt_files`) match a file by it.
pub(crate) fn public_addresses(uris: &[String]) -> Vec<String> {
    uris.iter()
        .map(|uri| crate::file::prefix::public_path_of(uri.strip_prefix("local://").unwrap_or(uri)))
        .collect()
}

/// What `fields`, the values of the stored item `item` of `item_type`, reference,
/// with the type's field definitions read on `conn` as the item's own site has
/// them: for a writer that has not already extracted them.
pub(crate) async fn references_of(
    conn: &mut PgConnection,
    item: Uuid,
    item_type: &str,
    fields: &serde_json::Value,
) -> Result<FileReferences> {
    let definitions = load_item_field_definitions(conn, item, item_type).await?;
    Ok(extract_file_references(fields, &definitions))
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
    for definition in definitions.iter().filter(|d| is_file_field(d)) {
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
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x.
#[allow(deprecated)]
mod tests {
    use super::*;

    #[test]
    fn distinct_uuids_keeps_the_first_of_each_in_order() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        assert_eq!(
            distinct_uuids(Some(&serde_json::json!([b, a, b, "x", 3]))),
            [b, a]
        );
        assert_eq!(distinct_uuids(Some(&serde_json::json!(a.to_string()))), [a]);
        assert!(distinct_uuids(Some(&serde_json::json!(null))).is_empty());
        assert!(distinct_uuids(None).is_empty());
    }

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
