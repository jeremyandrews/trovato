//! Document ingest: an uploaded document becomes Markdown in a long text field.
//!
//! A site builder maps a File field of a content type to a long text field of
//! the same type. When a document is attached or replaced, a job is queued;
//! the worker converts the file through the kernel's `doc-convert` interface
//! and writes the Markdown, in the `markdown` text format, into the long text
//! field, so search and the item view see the document's words.
//!
//! The plugin keeps two tables: the mappings, and one status row per item and
//! source field (the file last asked for, and queued, converted or failed).
//! The status row is also how the plugin tells that a save changed the file:
//! the worker's own write to the target field leaves the file as it was, so it
//! never queues another job.
//!
//! The queue is at least once, so the worker is idempotent: it skips a job
//! whose file the field no longer holds, and it writes nothing when the field
//! already holds the same Markdown. A permanent failure (a scanned PDF, a
//! damaged file) is recorded and the job consumed; a transient one traps so
//! the queue retries it.

use serde_json::{Value, json};
use trovato_sdk::host;
use trovato_sdk::prelude::*;
use trovato_sdk::render::escape_html;
use trovato_sdk::types::{
    AdminNavDefinition, ApiRequest, ApiResponse, MenuRoute, QueueOptions, StatusMessage,
};

/// Plugin name, for logging.
const PLUGIN_NAME: &str = "trovato_doc_ingest";
/// The queue this plugin owns.
const QUEUE: &str = "doc_ingest";
/// Gate of the admin pages.
const PERM_ADMINISTER: &str = "administer doc ingest";
/// The admin page.
const BASE: &str = "/admin/config/content/doc-ingest";
/// The ajax trigger of the "convert again" button, followed by `:field`; the item is the one the form edits.
const TRIGGER: &str = "doc_ingest_reconvert";
/// How many items one "convert existing" request queues.
const BATCH: usize = 100;
/// The id of the add form.
const ADD_FORM: &str = "trovato_doc_ingest_add";

// ─── Declarations ────────────────────────────────────────────────────

/// The permission that gates the admin page.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        PERM_ADMINISTER,
        "Map File fields to Markdown fields and convert existing uploads",
    )]
}

/// The admin sidebar link.
#[plugin_tap]
pub fn tap_admin_nav() -> Vec<AdminNavDefinition> {
    vec![
        AdminNavDefinition::new("System", "Document ingest", BASE, PERM_ADMINISTER)
            .card("Convert uploaded documents into Markdown fields."),
    ]
}

/// The admin routes.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    let admin = |method: &str, path: &str, callback: &str, title: &str| {
        MenuRoute::route(method, path, callback)
            .title(title)
            .permission(PERM_ADMINISTER)
    };
    vec![
        admin("GET", BASE, "admin", "Document ingest")
            .parent("/admin/config")
            .visible(),
        admin("POST", BASE, "add", "Add a mapping"),
        admin(
            "POST",
            &format!("{BASE}/:id/remove"),
            "remove",
            "Remove a mapping",
        ),
        admin(
            "POST",
            &format!("{BASE}/:id/toggle"),
            "toggle",
            "Enable or disable a mapping",
        ),
        admin(
            "POST",
            &format!("{BASE}/:id/convert"),
            "convert_existing",
            "Convert existing uploads",
        ),
    ]
}

/// The one queue, drained one job at a time per worker.
#[plugin_tap]
pub fn tap_queue_info() -> Value {
    json!([{ "name": QUEUE, "concurrency": 1 }])
}

/// Serve the admin pages.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "admin" => admin_page(&request, None),
        "add" => add_mapping(&request),
        "remove" => remove_mapping(&request),
        "toggle" => toggle_mapping(&request),
        "convert_existing" => convert_existing(&request),
        other => ApiResponse::error(404, &format!("no such callback: {other}")),
    }
}

// ─── Plumbing ────────────────────────────────────────────────────────

fn rows(sql: &str, params: &[Value]) -> Vec<Value> {
    match host::query_raw(sql, params) {
        Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
        Err(code) => {
            host::log("error", PLUGIN_NAME, &format!("query failed: {code}"));
            Vec::new()
        }
    }
}

/// Like [`rows`], but a failed query is an error, for the places where reading nothing
/// must not be taken for "there is nothing".
fn try_rows(sql: &str, params: &[Value]) -> Result<Vec<Value>, String> {
    let json = host::query_raw(sql, params).map_err(|code| format!("query failed: {code}"))?;
    serde_json::from_str(&json).map_err(|e| format!("unreadable rows: {e}"))
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The first file id a File field's value names: a uuid string or an array.
fn first_file_id(value: Option<&Value>) -> Option<String> {
    let candidate = match value? {
        Value::Array(values) => values.first()?.as_str()?,
        other => other.as_str()?,
    };
    Uuid::parse_str(candidate.trim())
        .ok()
        .map(|id| id.to_string())
}

/// One mapping of a content type's source field, when it is enabled.
struct Mapping {
    source: String,
    target: String,
}

fn enabled_mappings_checked(item_type: &str) -> Result<Vec<Mapping>, String> {
    Ok(try_rows(
        "SELECT source_field, target_field FROM doc_ingest_mapping \
         WHERE item_type = $1 AND enabled ORDER BY source_field",
        &[json!(item_type)],
    )?
    .iter()
    .map(|row| Mapping {
        source: text(row, "source_field").to_string(),
        target: text(row, "target_field").to_string(),
    })
    .collect())
}

/// The enabled mappings of a type; a failed read is no mappings.
fn enabled_mappings(item_type: &str) -> Vec<Mapping> {
    enabled_mappings_checked(item_type).unwrap_or_default()
}

/// The recorded state of one item's source field.
struct Status {
    file_id: String,
    target: String,
    status: String,
    words: Option<i64>,
    warnings: i64,
    reason: String,
}

fn status_of(item_id: &str, source: &str) -> Option<Status> {
    let found = rows(
        "SELECT file_id::text AS file_id, COALESCE(target_field, '') AS target_field, status, words, warnings, reason \
         FROM doc_ingest_status WHERE item_id = $1::uuid AND source_field = $2",
        &[json!(item_id), json!(source)],
    );
    let row = found.first()?;
    Some(Status {
        file_id: text(row, "file_id").to_string(),
        target: text(row, "target_field").to_string(),
        status: text(row, "status").to_string(),
        words: row.get("words").and_then(Value::as_i64),
        warnings: row.get("warnings").and_then(Value::as_i64).unwrap_or(0),
        reason: text(row, "reason").to_string(),
    })
}

/// Drop the `queued` row of this very file, leaving a newer one alone.
fn forget_queued(item_id: &str, source: &str, file_id: &str) {
    let _ = host::execute_raw(
        "DELETE FROM doc_ingest_status WHERE item_id = $1::uuid AND source_field = $2 \
         AND file_id = $3::uuid AND status = 'queued'",
        &[json!(item_id), json!(source), json!(file_id)],
    );
}

/// Record that `file_id` is waiting to be converted and queue the job. Returns
/// whether the job was queued; a refused queue leaves no `queued` row behind.
fn enqueue(item_id: &str, source: &str, target: &str, file_id: &str) -> bool {
    let recorded = host::execute_raw(
        "INSERT INTO doc_ingest_status (item_id, source_field, file_id, target_field, status, words, warnings, reason, changed) \
         VALUES ($1::uuid, $2, $3::uuid, $4, 'queued', NULL, 0, NULL, EXTRACT(EPOCH FROM NOW())::bigint) \
         ON CONFLICT (item_id, source_field) DO UPDATE SET file_id = EXCLUDED.file_id, target_field = EXCLUDED.target_field, \
         status = 'queued', words = NULL, warnings = 0, reason = NULL, changed = EXCLUDED.changed",
        &[json!(item_id), json!(source), json!(file_id), json!(target)],
    );
    if let Err(code) = recorded {
        host::log(
            "error",
            PLUGIN_NAME,
            &format!("recording status failed: {code}"),
        );
        return false;
    }
    let payload = json!({
        "item_id": item_id,
        "source_field": source,
        "target_field": target,
        "file_id": file_id,
    });
    if let Err(code) = host::queue_enqueue(QUEUE, &payload, &QueueOptions::default()) {
        host::log(
            "error",
            PLUGIN_NAME,
            &format!("queue refused the job: {code}"),
        );
        forget_queued(item_id, source, file_id);
        return false;
    }
    true
}

fn forget(item_id: &str, source: &str) {
    let _ = host::execute_raw(
        "DELETE FROM doc_ingest_status WHERE item_id = $1::uuid AND source_field = $2",
        &[json!(item_id), json!(source)],
    );
}

// ─── Saves ───────────────────────────────────────────────────────────

/// Queue a conversion for every enabled mapping whose file changed.
fn on_save(item: &Item) {
    let item_id = item.id.to_string();
    for mapping in enabled_mappings(&item.item_type) {
        match first_file_id(item.fields.get(&mapping.source)) {
            Some(file_id) => {
                // The file the status row already names is not a change: the
                // worker's own write to the target field lands here too.
                let known = status_of(&item_id, &mapping.source);
                if known.is_none_or(|s| s.file_id != file_id || s.target != mapping.target) {
                    enqueue(&item_id, &mapping.source, &mapping.target, &file_id);
                }
            }
            None => forget(&item_id, &mapping.source),
        }
    }
}

/// A new item with a document attached.
#[plugin_tap]
pub fn tap_item_insert(item: Item) -> Value {
    on_save(&item);
    json!({})
}

/// A saved item whose document may have changed.
#[plugin_tap]
pub fn tap_item_update(item: Item) -> Value {
    on_save(&item);
    json!({})
}

/// A deleted item takes its status rows with it.
#[plugin_tap]
pub fn tap_item_delete(item: Item) -> Value {
    let _ = host::execute_raw(
        "DELETE FROM doc_ingest_status WHERE item_id = $1::uuid",
        &[json!(item.id.to_string())],
    );
    json!({})
}

// ─── The worker ──────────────────────────────────────────────────────

/// Why a permanent failure is recorded, in words an editor can act on.
fn permanent_reason(code: i32) -> Option<&'static str> {
    use trovato_sdk::host_errors::*;
    match code {
        ERR_DOC_NEEDS_OCR => Some(
            "The PDF has no text layer (it looks scanned) and text recognition is not available.",
        ),
        ERR_DOC_TOO_LARGE => Some("The document is too large or has too many pages to convert."),
        ERR_DOC_MALFORMED => {
            Some("The document could not be read; it may be damaged or password protected.")
        }
        ERR_DOC_UNSUPPORTED => Some("This kind of file cannot be converted."),
        ERR_DOC_NOT_FOUND => Some("The uploaded file no longer exists."),
        ERR_DOC_DENIED => Some("The file could not be read for conversion."),
        _ => None,
    }
}

fn record_failed(item_id: &str, source: &str, file_id: &str, reason: &str) -> Result<(), String> {
    host::execute_raw(
        "UPDATE doc_ingest_status SET status = 'failed', reason = $4, words = NULL, \
         changed = EXTRACT(EPOCH FROM NOW())::bigint \
         WHERE item_id = $1::uuid AND source_field = $2 AND file_id = $3::uuid",
        &[json!(item_id), json!(source), json!(file_id), json!(reason)],
    )
    .map(|_| ())
    .map_err(|code| format!("recording the failure failed: {code}, will retry"))
}

fn record_converted(
    item_id: &str,
    source: &str,
    file_id: &str,
    words: i64,
    warnings: i64,
) -> Result<(), String> {
    // Only the row of this very file: a newer upload has its own row now.
    host::execute_raw(
        "UPDATE doc_ingest_status SET status = 'converted', words = $4, warnings = $5, \
         reason = NULL, changed = EXTRACT(EPOCH FROM NOW())::bigint \
         WHERE item_id = $1::uuid AND source_field = $2 AND file_id = $3::uuid",
        &[
            json!(item_id),
            json!(source),
            json!(file_id),
            json!(words),
            json!(warnings),
        ],
    )
    .map(|_| ())
    .map_err(|code| format!("recording the result failed: {code}, will retry"))
}

/// Does the item still hold `file_id` in `source`? `Ok(None)` when the item is
/// gone.
fn current_file(item_id: &str, source: &str) -> Result<Option<(Item, Option<String>)>, String> {
    match host::get_item(item_id) {
        Ok(Some(item)) => {
            let file = first_file_id(item.fields.get(source));
            Ok(Some((item, file)))
        }
        Ok(None) => Ok(None),
        Err(code) => Err(format!("reading the item failed: {code}")),
    }
}

/// Convert one document. `Err` is a transient failure the queue retries; `Ok`
/// consumes the job, whatever became of it.
#[plugin_tap_result]
pub fn tap_queue_worker(job: Value) -> Result<Value, String> {
    let field = |key: &str| {
        job.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let (item_id, source, target, file_id) = (
        field("item_id"),
        field("source_field"),
        field("target_field"),
        field("file_id"),
    );
    if Uuid::parse_str(&item_id).is_err() || Uuid::parse_str(&file_id).is_err() {
        return Ok(json!({ "status": "skipped", "why": "bad job" }));
    }
    let skipped = |why: &str| Ok(json!({ "status": "skipped", "why": why }));

    let Some((item, held)) = current_file(&item_id, &source)? else {
        forget(&item_id, &source);
        return skipped("item gone");
    };
    if held.as_deref() != Some(file_id.as_str()) {
        return skipped("superseded");
    }
    // The mapping may have been removed or changed since the job was queued.
    let still_mapped = enabled_mappings_checked(&item.item_type)?
        .iter()
        .any(|m| m.source == source && m.target == target);
    if !still_mapped {
        // Another target may have been queued for this source meanwhile; its
        // status row is not this job's to remove.
        let remapped = enabled_mappings_checked(&item.item_type)?
            .iter()
            .any(|m| m.source == source);
        if !remapped {
            forget(&item_id, &source);
        }
        return skipped("mapping gone");
    }
    // A job delivered twice, or after the work was done: converting again would
    // save the document's images again for the same Markdown. The button and a
    // new upload record `queued` first, so they are never mistaken for this.
    if status_of(&item_id, &source)
        .is_some_and(|s| s.status == "converted" && s.file_id == file_id && s.target == target)
    {
        return skipped("already converted");
    }

    let converted = match host::convert_file(&file_id, "") {
        Ok(answer) => answer,
        Err(code) => {
            return match permanent_reason(code) {
                Some(reason) => {
                    record_failed(&item_id, &source, &file_id, reason)?;
                    Ok(json!({ "status": "failed", "reason": reason }))
                }
                None => Err(format!(
                    "conversion of {file_id} failed with code {code}, will retry"
                )),
            };
        }
    };
    let answer: Value =
        serde_json::from_str(&converted).map_err(|e| format!("unreadable answer: {e}"))?;
    let markdown = answer
        .get("markdown")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let words = answer
        .pointer("/report/words")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let warnings = answer
        .pointer("/report/warnings")
        .and_then(Value::as_array)
        .map_or(0, |w| w.len() as i64);

    // A newer upload may have landed while the conversion ran.
    // Read again, so the write carries what the item holds now.
    let item = match current_file(&item_id, &source)? {
        Some((item, Some(held))) if held == file_id => item,
        _ => return skipped("superseded"),
    };

    let already = item.get_text_value(&target);
    let same = already
        .as_ref()
        .is_some_and(|t| t.value == markdown && t.format == "markdown");
    if !same {
        // `save-item` replaces the field map, so send every field the item has.
        let mut fields = serde_json::to_value(&item.fields).unwrap_or_else(|_| json!({}));
        fields[target.as_str()] = json!({ "value": markdown, "format": "markdown" });
        let saved = host::save_item(&json!({ "id": item_id, "fields": fields }));
        match saved {
            Ok(_) => {}
            Err(code) if code == trovato_sdk::host_errors::ERR_ITEM_INVALID_FIELDS => {
                let reason = "The target field could not take the converted text.";
                record_failed(&item_id, &source, &file_id, reason)?;
                return Ok(json!({ "status": "failed", "reason": reason }));
            }
            Err(code) => return Err(format!("writing the item failed: {code}, will retry")),
        }
    }
    record_converted(&item_id, &source, &file_id, words, warnings)?;
    Ok(json!({ "status": "converted", "words": words }))
}

// ─── The item form ───────────────────────────────────────────────────

/// The item id a form's action names (`/admin/content/<uuid>/edit`).
fn item_id_in(action: &str) -> Option<String> {
    action
        .split(['/', '?', '#'])
        .find_map(|part| Uuid::parse_str(part).ok())
        .map(|id| id.to_string())
}

/// The status block shown under a mapped File field.
fn status_block(source: &str, status: Option<&Status>) -> String {
    let line = match status {
        None => "No conversion has run for this document.".to_string(),
        Some(s) => match s.status.as_str() {
            "queued" => "Markdown conversion: queued.".to_string(),
            "converted" => {
                let mut line = format!(
                    "Markdown conversion: converted, {} words",
                    s.words.unwrap_or(0)
                );
                if s.warnings > 0 {
                    line.push_str(&format!(", {} warnings", s.warnings));
                }
                line.push('.');
                line
            }
            _ => format!("Markdown conversion: failed. {}", s.reason),
        },
    };
    format!(
        "<div id=\"doc-ingest-status-{source}\" class=\"doc-ingest-status\" data-status=\"{state}\">\
         <p>{line}</p>\
         <button type=\"button\" class=\"button button--secondary\" data-ajax-trigger=\"{TRIGGER}:{source}\">\
         Convert to Markdown again</button></div>",
        source = escape_html(source),
        state = escape_html(status.map_or("none", |s| s.status.as_str())),
        line = escape_html(&line),
    )
}

/// Show the conversion status under each mapped File field of an item edit form.
#[plugin_tap]
pub fn tap_form_alter(mut form: Value) -> Value {
    let Some(form_id) = form.get("form_id").and_then(Value::as_str) else {
        return form;
    };
    let Some(item_type) = form_id.strip_prefix("item_edit_") else {
        return form;
    };
    let item_type = item_type.to_string();
    let Some(item_id) = form
        .get("action")
        .and_then(Value::as_str)
        .and_then(item_id_in)
    else {
        return form;
    };
    for mapping in enabled_mappings(&item_type) {
        let Some(element) = form.pointer(&format!("/elements/{}", mapping.source)) else {
            continue;
        };
        let weight = element.get("weight").and_then(Value::as_i64).unwrap_or(0);
        let status = status_of(&item_id, &mapping.source);
        form["elements"][format!("doc_ingest_status_{}", mapping.source)] = json!({
            "type": "markup",
            "value": status_block(&mapping.source, status.as_ref()),
            "weight": weight + 1,
        });
    }
    form
}

/// The "Convert to Markdown again" button. The kernel has checked the token and
/// that the editor may edit the form's item, and passes that item's id; this
/// checks the trigger names a mapped file field of it.
#[plugin_tap]
pub fn tap_form_ajax(input: Value) -> Value {
    let trigger = input.get("trigger").and_then(Value::as_str).unwrap_or("");
    let Some(rest) = trigger
        .strip_prefix(TRIGGER)
        .and_then(|r| r.strip_prefix(':'))
    else {
        return json!({});
    };
    let source = rest;
    // The item is the one the form edits, which the kernel checked the user may
    // edit. A trigger never names an item, so it cannot reach another.
    let Some(item_id) = input.get("item_id").and_then(Value::as_str) else {
        return json!({});
    };
    let form_type = input
        .get("form_id")
        .and_then(Value::as_str)
        .and_then(|id| id.strip_prefix("item_edit_"))
        .unwrap_or("");
    let Ok(Some(item)) = host::get_item(item_id) else {
        return json!({});
    };
    if item.item_type != form_type {
        return json!({});
    }
    let item_id = item.id.to_string();
    let Some(mapping) = enabled_mappings(&item.item_type)
        .into_iter()
        .find(|m| m.source == source)
    else {
        return json!({});
    };
    let Some(file_id) = first_file_id(item.fields.get(source)) else {
        return json!({});
    };
    // A job already waiting for this file is not doubled.
    let waiting = status_of(&item_id, source).is_some_and(|s| {
        s.status == "queued" && s.file_id == file_id && s.target == mapping.target
    });
    if !waiting {
        enqueue(&item_id, source, &mapping.target, &file_id);
    }
    let status = status_of(&item_id, source);
    let block = status_block(source, status.as_ref());
    json!({ "commands": [{
        "command": "replace",
        "selector": format!("#doc-ingest-status-{source}"),
        "html": block,
    }] })
}

// ─── The admin page ──────────────────────────────────────────────────

/// A content type that has at least one File field and one long text field.
struct TypeFields {
    machine: String,
    label: String,
    files: Vec<(String, String)>,
    longs: Vec<(String, String)>,
}

fn content_types() -> Vec<TypeFields> {
    let mut out = Vec::new();
    for row in rows(
        "SELECT type, label, settings -> 'fields' AS fields FROM item_type ORDER BY label",
        &[],
    ) {
        let mut found = TypeFields {
            machine: text(&row, "type").to_string(),
            label: text(&row, "label").to_string(),
            files: Vec::new(),
            longs: Vec::new(),
        };
        let fields = match row.get("fields") {
            Some(Value::Array(fields)) => fields.clone(),
            Some(Value::String(raw)) => serde_json::from_str(raw).unwrap_or_default(),
            _ => Vec::new(),
        };
        for field in &fields {
            let name = text(field, "field_name").to_string();
            let label = text(field, "label").to_string();
            match field.get("field_type").and_then(Value::as_str) {
                Some("File") => found.files.push((name, label)),
                Some("TextLong") => found.longs.push((name, label)),
                _ => {}
            }
        }
        if !found.files.is_empty() && !found.longs.is_empty() {
            out.push(found);
        }
    }
    out
}

fn label_for(fields: &[(String, String)], name: &str) -> String {
    fields
        .iter()
        .find(|(n, _)| n == name)
        .map_or_else(|| name.to_string(), |(_, l)| format!("{l} ({name})"))
}

fn post_form(request: &ApiRequest, path: &str, label: &str) -> String {
    format!(
        "<form method=\"post\" action=\"{}\" class=\"inline-form\">\
         <input type=\"hidden\" name=\"_token\" value=\"{}\">\
         <button type=\"submit\" class=\"button button--small\">{}</button></form>",
        escape_html(path),
        escape_html(&request.csrf_token),
        escape_html(label),
    )
}

/// The list of mappings and the way to add one.
fn admin_page(request: &ApiRequest, error: Option<&str>) -> ApiResponse {
    let types = content_types();
    let mappings = rows(
        "SELECT id::text AS id, item_type, source_field, target_field, enabled \
         FROM doc_ingest_mapping ORDER BY item_type, source_field",
        &[],
    );
    let mut body = String::from(
        "<p>Map a File field to a long text field of the same content type. Each time a \
         document is attached or replaced, it is converted to Markdown in the background \
         and written into the long text field.</p>",
    );
    if let Some(message) = error {
        body.push_str(&format!(
            "<p class=\"form-error\" role=\"alert\">{}</p>",
            escape_html(message)
        ));
    }
    if mappings.is_empty() {
        body.push_str("<p>No document is converted yet. Add a mapping below.</p>");
    } else {
        body.push_str(
            "<table class=\"table\"><thead><tr><th>Content type</th><th>File field</th>\
             <th>Markdown field</th><th>Enabled</th><th>Actions</th></tr></thead><tbody>",
        );
        for row in &mappings {
            let id = text(row, "id");
            let item_type = text(row, "item_type");
            let known = types.iter().find(|t| t.machine == item_type);
            let enabled = row.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            body.push_str(&format!(
                "<tr><td>{ty}</td><td>{src}</td><td>{dst}</td><td>{on}</td><td>{convert} {toggle} {remove}</td></tr>",
                ty = escape_html(known.map_or(item_type, |t| t.label.as_str())),
                src = escape_html(&known.map_or_else(
                    || text(row, "source_field").to_string(),
                    |t| label_for(&t.files, text(row, "source_field")),
                )),
                dst = escape_html(&known.map_or_else(
                    || text(row, "target_field").to_string(),
                    |t| label_for(&t.longs, text(row, "target_field")),
                )),
                on = if enabled { "Yes" } else { "No" },
                convert = post_form(request, &format!("{BASE}/{id}/convert"), "Convert existing"),
                toggle = post_form(
                    request,
                    &format!("{BASE}/{id}/toggle"),
                    if enabled { "Disable" } else { "Enable" },
                ),
                remove = post_form(request, &format!("{BASE}/{id}/remove"), "Remove"),
            ));
        }
        body.push_str("</tbody></table>");
    }

    body.push_str("<h2>Add a mapping</h2>");
    let chosen = request
        .query
        .get("type")
        .and_then(|t| types.iter().find(|candidate| &candidate.machine == t));
    let options: Vec<Value> = types.iter().map(|t| json!([t.machine, t.label])).collect();
    let mut response = ApiResponse::themed("Document ingest", String::new());
    match chosen {
        None if types.is_empty() => {
            body.push_str("<p>No content type has both a File field and a long text field.</p>");
        }
        None => {
            body.push_str(&format!(
                "<form method=\"get\" action=\"{BASE}\" class=\"inline-form\">\
                 <label for=\"doc-ingest-type\">Content type</label> \
                 <select id=\"doc-ingest-type\" name=\"type\">"
            ));
            for option in &options {
                body.push_str(&format!(
                    "<option value=\"{}\">{}</option>",
                    escape_html(option[0].as_str().unwrap_or("")),
                    escape_html(option[1].as_str().unwrap_or("")),
                ));
            }
            body.push_str(
                "</select> <button type=\"submit\" class=\"button\">Choose</button></form>",
            );
        }
        Some(found) => {
            let pick = |fields: &[(String, String)]| -> Vec<Value> {
                fields
                    .iter()
                    .map(|(name, label)| json!([name, format!("{label} ({name})")]))
                    .collect()
            };
            body.push_str(&format!(
                "<p>Content type: <strong>{}</strong>. <a href=\"{BASE}\">Choose another</a></p>",
                escape_html(&found.label)
            ));
            response = response.with_form(json!({
                "form_id": ADD_FORM,
                "elements": {
                    "item_type": {"type": "hidden", "default_value": found.machine},
                    "source_field": {
                        "type": "select", "title": "File field", "required": true,
                        "options": pick(&found.files),
                    },
                    "target_field": {
                        "type": "select", "title": "Markdown field", "required": true,
                        "description": "The long text field that receives the converted text. Anything typed there is replaced on each conversion.",
                        "options": pick(&found.longs),
                    },
                    "add": {"type": "submit", "value": "Add mapping", "weight": 10},
                }
            }));
        }
    }
    response.body = body;
    response
}

fn parse_id(request: &ApiRequest) -> Option<String> {
    Uuid::parse_str(request.params.get("id")?)
        .ok()
        .map(|id| id.to_string())
}

fn back(message: StatusMessage) -> ApiResponse {
    ApiResponse::redirect(BASE).with_message(message)
}

fn add_mapping(request: &ApiRequest) -> ApiResponse {
    let value = |name: &str| request.form_value(name).unwrap_or("").to_string();
    let (item_type, source, target) = (
        value("item_type"),
        value("source_field"),
        value("target_field"),
    );
    let types = content_types();
    let valid = types
        .iter()
        .find(|t| t.machine == item_type)
        .is_some_and(|t| {
            t.files.iter().any(|(n, _)| *n == source) && t.longs.iter().any(|(n, _)| *n == target)
        });
    if !valid {
        let mut page = admin_page(
            request,
            Some("Choose a File field and a long text field of one content type."),
        );
        page.status = 422;
        return page;
    }
    match host::execute_raw(
        "INSERT INTO doc_ingest_mapping (item_type, source_field, target_field, enabled) \
         VALUES ($1, $2, $3, TRUE) \
         ON CONFLICT (item_type, source_field) DO UPDATE SET target_field = EXCLUDED.target_field, enabled = TRUE",
        &[json!(item_type), json!(source), json!(target)],
    ) {
        Ok(_) => back(StatusMessage::status("The mapping was saved.")),
        Err(code) => {
            host::log(
                "error",
                PLUGIN_NAME,
                &format!("saving a mapping failed: {code}"),
            );
            ApiResponse::error(500, "could not save the mapping")
        }
    }
}

fn remove_mapping(request: &ApiRequest) -> ApiResponse {
    let Some(id) = parse_id(request) else {
        return ApiResponse::error(404, "no such mapping");
    };
    match host::execute_raw(
        "DELETE FROM doc_ingest_mapping WHERE id = $1::uuid",
        &[json!(id)],
    ) {
        Ok(0) => return ApiResponse::error(404, "no such mapping"),
        Ok(_) => {}
        Err(_) => return ApiResponse::error(500, "could not remove the mapping"),
    }
    back(StatusMessage::status(
        "The mapping was removed. Converted text stays where it is.",
    ))
}

fn toggle_mapping(request: &ApiRequest) -> ApiResponse {
    let Some(id) = parse_id(request) else {
        return ApiResponse::error(404, "no such mapping");
    };
    match host::execute_raw(
        "UPDATE doc_ingest_mapping SET enabled = NOT enabled WHERE id = $1::uuid",
        &[json!(id)],
    ) {
        Ok(0) => return ApiResponse::error(404, "no such mapping"),
        Ok(_) => {}
        Err(_) => return ApiResponse::error(500, "could not update the mapping"),
    }
    back(StatusMessage::status("The mapping was updated."))
}

/// The items of a mapping's type that hold a document not yet converted. An
/// item already queued, or converted into this target, for the same file is
/// left out, so repeating the action works through the rest; a failed one is
/// tried again once whatever made it fail has been put right.
macro_rules! pending_from {
    () => {
        concat!(
            "FROM (SELECT i.id, CASE WHEN jsonb_typeof(i.fields -> $2) = 'array' ",
            "THEN i.fields -> $2 ->> 0 ELSE i.fields ->> $2 END AS file_text ",
            "FROM item i WHERE i.type = $1) held ",
            "LEFT JOIN doc_ingest_status s ON s.item_id = held.id AND s.source_field = $2 ",
            "WHERE held.file_text ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' ",
            "AND (s.item_id IS NULL OR s.file_id::text <> lower(held.file_text) ",
            "OR s.target_field IS DISTINCT FROM $3 OR s.status = 'failed')"
        )
    };
}

fn convert_existing(request: &ApiRequest) -> ApiResponse {
    let Some(id) = parse_id(request) else {
        return ApiResponse::error(404, "no such mapping");
    };
    let found = rows(
        "SELECT item_type, source_field, target_field, enabled FROM doc_ingest_mapping WHERE id = $1::uuid",
        &[json!(id)],
    );
    let Some(mapping) = found.first() else {
        return ApiResponse::error(404, "no such mapping");
    };
    if !mapping
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return back(StatusMessage::warning(
            "Enable the mapping before converting.",
        ));
    }
    let (item_type, source, target) = (
        text(mapping, "item_type"),
        text(mapping, "source_field"),
        text(mapping, "target_field"),
    );
    let batch = rows(
        concat!(
            "SELECT held.id::text AS id, held.file_text AS file_text ",
            pending_from!(),
            " ORDER BY held.id LIMIT $4"
        ),
        &[json!(item_type), json!(source), json!(target), json!(BATCH)],
    );
    let mut queued = 0usize;
    let mut skipped = 0usize;
    for row in &batch {
        let item_id = text(row, "id");
        match Uuid::parse_str(text(row, "file_text").trim()) {
            Ok(file_id) => {
                if enqueue(item_id, source, target, &file_id.to_string()) {
                    queued += 1;
                } else {
                    skipped += 1;
                }
            }
            // A value that is no file id will never convert; record nothing
            // and count it so the person running this can see it.
            Err(_) => skipped += 1,
        }
    }
    let remaining = rows(
        concat!("SELECT count(*)::bigint AS n ", pending_from!()),
        &[json!(item_type), json!(source), json!(target)],
    )
    .first()
    .and_then(|row| row.get("n").and_then(Value::as_i64))
    .unwrap_or(0);
    let mut message = format!("Queued {queued} documents for conversion.");
    if skipped > 0 {
        message.push_str(&format!(" {skipped} could not be queued."));
    }
    if remaining > 0 && queued > 0 {
        message.push_str(&format!(" {remaining} more are waiting: run it again."));
    }
    back(StatusMessage::status(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_value_names_its_first_id() {
        let id = "0193a5a0-0001-7000-8000-000000000001";
        assert_eq!(first_file_id(Some(&json!(id))).as_deref(), Some(id));
        assert_eq!(first_file_id(Some(&json!([id, "x"]))).as_deref(), Some(id));
        assert_eq!(first_file_id(Some(&json!(""))), None);
        assert_eq!(first_file_id(None), None);
    }

    #[test]
    fn the_item_id_comes_from_the_form_action() {
        let id = "0193a5a0-0001-7000-8000-000000000001";
        assert_eq!(
            item_id_in(&format!("/admin/content/{id}/edit")).as_deref(),
            Some(id)
        );
        assert_eq!(item_id_in("/admin/content/add/page"), None);
    }

    #[test]
    fn every_permanent_code_has_a_reason_and_a_timeout_has_none() {
        use trovato_sdk::host_errors::*;
        for code in [
            ERR_DOC_NOT_FOUND,
            ERR_DOC_TOO_LARGE,
            ERR_DOC_NEEDS_OCR,
            ERR_DOC_MALFORMED,
            ERR_DOC_UNSUPPORTED,
            ERR_DOC_DENIED,
        ] {
            assert!(permanent_reason(code).is_some());
        }
        assert!(permanent_reason(ERR_DOC_TIMED_OUT).is_none());
        assert!(permanent_reason(ERR_NO_SERVICES).is_none());
    }
}
