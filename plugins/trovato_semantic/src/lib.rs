//! Semantic search for Trovato.
//!
//! This plugin owns the embedding tables, `item_embeddings` and
//! `item_embed_state`. It writes the embeddings, and answers semantic Gather
//! filters from them. With it off nothing about embeddings runs: no job is
//! queued on a save, no sweep runs on cron and no embedding request leaves for
//! the AI provider.
//!
//! # Writing embeddings
//!
//! `tap_item_update_index` fires after an item is saved, a create or an
//! update. The plugin records the item `pending` in `item_embed_state` and
//! queues one job on its own `embed` queue; the save never waits on the AI
//! provider. The queue worker loads the item as it is now, drops the job when
//! the item is gone, has no state row (this plugin no longer keeps it) or a
//! newer save changed its text (that save queued its own job), asks the AI provider for an embedding through the `ai-request` host
//! call, and stores the vector with `db.store-embedding`, which takes the
//! item's site from the item row. The status becomes `indexed`. A provider
//! failure fails the job, so the queue retries it with backoff and finally
//! dead letters it; the status shows `failed` with the error until a later
//! attempt lands. No provider configured, or the AI feature off, leaves the
//! item `pending` and drops the job: a missing setting is not a failure.
//!
//! `tap_cron` sweeps a page of items on each tick for ones this plugin has
//! never seen, which is how items saved before the plugin was enabled get
//! their embedding. The admin screen's backfill, for a changed embedding model
//! or after failures, queues the items that are not `indexed` under the
//! model in use.
//!
//! # Answering filters
//!
//! A Gather filter that names this provider (the `semantic_similarity`
//! operator, or `{"ranked": "trovato_semantic"}`) is resolved in two steps. The
//! kernel embeds the filter's text with the site's embedding provider, then
//! calls `tap_ranked_candidates` on this plugin alone, with the vector. The
//! plugin runs the similarity query through the kernel's
//! `db.similarity-search` host call, which refuses any table this plugin does
//! not own and scopes the search to the request's site, and answers the item
//! ids nearest the vector, best first.
//!
//! The ids only narrow a Gather. Item access applies to every row it lists, as
//! for any other filter, so a provider can never show a row the viewer may not
//! see.
//!
//! With this plugin disabled a semantic filter fails loudly: an administrator
//! sees an error naming this plugin, and everyone else sees no rows.

mod embed;

use serde_json::{Value, json};
use trovato_sdk::host::{self, db};
use trovato_sdk::host_errors;
use trovato_sdk::render::escape_html;
use trovato_sdk::types::{
    AiRequest, ApiRequest, ApiResponse, Item, MenuRoute, RANKED_CANDIDATES_REQUEST_VERSION,
    RankedCandidatesRequest, RankedCandidatesResponse,
};
use trovato_sdk::{plugin_tap, plugin_tap_result};

/// This plugin's name: the provider it answers for, and the log trail.
const PLUGIN: &str = "trovato_semantic";

/// The table the similarity query ranks.
const EMBEDDINGS_TABLE: &str = "item_embeddings";

/// The table that records each item's embedding state, keyed by the item's id
/// as text (see its migration for why).
const STATUS_TABLE: &str = "item_embed_state";

/// The queue the embed jobs run on.
const QUEUE: &str = "embed";

/// The variable holding where the cron sweep resumes.
const SWEEP_CURSOR: &str = "trovato_semantic_sweep_cursor";

/// The variable that holds the offset the next backfill starts at.
const BACKFILL_CURSOR: &str = "trovato_semantic_backfill_cursor";

/// How many items one cron tick looks at.
const SWEEP_PAGE: u64 = 25;

/// How many items one backfill looks at, in pages of [`BACKFILL_PAGE`].
const BACKFILL_ITEMS: u64 = 500;

/// The page size of a backfill's item listing (the listing's own cap).
const BACKFILL_PAGE: u64 = 100;

/// The admin screen's path.
const ADMIN_PATH: &str = "/admin/config/search/semantic";

/// Where the backfill form posts.
const BACKFILL_PATH: &str = "/admin/config/search/semantic/backfill";

/// The backfill form's id.
const BACKFILL_FORM: &str = "semantic_backfill";

/// The permission the screen asks, the one the search settings screen takes.
const ADMIN_PERMISSION: &str = "administer site";

/// The most rows the admin screen counts for one state.
const COUNT_CAP: u64 = 5000;

/// Answer a ranked candidate filter: the item ids nearest the vector.
///
/// Any failure (a request for another provider, a table that is not there
/// because pgvector is not installed) is an empty answer, which the kernel
/// turns into no match.
#[plugin_tap]
pub fn tap_ranked_candidates(request: RankedCandidatesRequest) -> RankedCandidatesResponse {
    if request.v != RANKED_CANDIDATES_REQUEST_VERSION || request.provider != PLUGIN {
        return RankedCandidatesResponse::default();
    }
    let rows = match db::similarity_search(&json!({
        "table": EMBEDDINGS_TABLE,
        "vector": request.vector,
        "model": request.model,
        "limit": request.limit,
        "network_wide": request.network_wide,
    })) {
        Ok(rows) => rows,
        Err(code) => {
            host::log(
                "warn",
                PLUGIN,
                &format!("similarity search failed with host error {code}"),
            );
            return RankedCandidatesResponse::default();
        }
    };
    RankedCandidatesResponse {
        ids: ids_in_order(&rows),
    }
}

/// The item ids of `rows`, nearest first, each once: an item embedded from
/// several fields ranks at its best field.
fn ids_in_order(rows: &[serde_json::Value]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    rows.iter()
        .filter_map(|row| row["item_id"].as_str())
        .filter(|id| seen.insert(*id))
        .map(str::to_string)
        .collect()
}

// ─── Embedding on save ───────────────────────────────────────────────

/// Record the item `pending` and queue its embed job.
///
/// Fired after a create or an update. Where the embedding table is not there
/// (pgvector is not installed) the item stays pending and nothing is queued: there is nowhere to store
/// the result.
#[plugin_tap]
pub fn tap_item_update_index(item: Item) -> Value {
    let text = embed::embedding_text(&item.title, &item.fields);
    if text.trim().is_empty() {
        return json!({});
    }
    let _ = queue_item(&item.id.to_string(), &embed::content_hash(&text));
    json!({})
}

/// A deleted item takes its state row with it: the table has no foreign key.
#[plugin_tap]
pub fn tap_item_delete(item: Item) -> Value {
    forget(&item.id.to_string());
    json!({})
}

/// Remove the state row of `item_id`, which no longer exists.
fn forget(item_id: &str) {
    let _ = db::delete(STATUS_TABLE, &json!({"item_key": item_id}));
}

/// Whether `item_id` has a state row: every item this plugin embeds does.
fn has_state(item_id: &str) -> Result<bool, i32> {
    db::select(&json!({
        "table": STATUS_TABLE,
        "columns": ["state"],
        "where": {"item_key": item_id},
        "limit": 1,
    }))
    .map(|rows| !rows.is_empty())
}

/// Mark `item_id` pending under `hash` and queue its job. An error when the
/// status table cannot be written or the job cannot be queued.
fn queue_item(item_id: &str, hash: &str) -> Result<(), i32> {
    mark(item_id, "pending", None, Some(hash), None).inspect_err(|code| {
        host::log(
            "debug",
            PLUGIN,
            &format!("could not record the embedding state: host error {code}"),
        );
    })?;
    // Without pgvector there is nowhere to store a vector: the item stays
    // pending and no job is queued.
    if !table_readable() {
        return Ok(());
    }
    host::queue_push(QUEUE, &json!({"item_id": item_id, "content_hash": hash})).inspect_err(
        |code| {
            host::log(
                "warn",
                PLUGIN,
                &format!("could not queue an embed job: host error {code}"),
            );
        },
    )
}

/// Write an item's row in `item_embed_status`.
///
/// `pending` keeps the model and time of an earlier embedding, so the old
/// vector stays findable until the new one lands; `indexed` and `failed`
/// record what happened.
fn mark(
    item_id: &str,
    state: &str,
    model: Option<&str>,
    hash: Option<&str>,
    error: Option<&str>,
) -> Result<(), i32> {
    let now = now_seconds();
    let mut data = json!({
        "item_key": item_id,
        "state": state,
        "last_error": error,
        "updated_at": now,
    });
    let mut update = vec!["state", "last_error", "updated_at"];
    if let Some(hash) = hash {
        data["content_hash"] = json!(hash);
        update.push("content_hash");
    }
    if let Some(model) = model {
        data["model"] = json!(model);
        data["embedded_at"] = json!(now);
        update.push("model");
        update.push("embedded_at");
    }
    db::upsert(
        STATUS_TABLE,
        &data,
        &json!({"target": ["item_key"], "update": update}),
    )
    .map(|_| ())
}

/// The time, in seconds since the epoch.
fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// What the queue asks of this plugin: one queue.
#[plugin_tap]
pub fn tap_queue_info() -> Value {
    json!([{"name": QUEUE, "concurrency": 2}])
}

/// Embed one item.
///
/// `Ok` consumes the job: the embedding landed, or the job no longer applies
/// (the item is gone or no longer kept, a newer save superseded it, or there is no provider to
/// ask). `Err` fails it, and the queue retries it and finally dead letters it.
#[plugin_tap_result]
pub fn tap_queue_worker(job: Value) -> Result<Value, String> {
    let (Some(item_id), Some(job_hash)) = (job["item_id"].as_str(), job["content_hash"].as_str())
    else {
        return Ok(json!({"status": "discarded"}));
    };
    // A job is queued after its item's row is written, so an item with none
    // was deleted, or let go by an upgrade: its text is not sent anywhere.
    if !has_state(item_id).map_err(|code| format!("read state: host error {code}"))? {
        return Ok(json!({"status": "not kept"}));
    }
    let item = match host::get_item(item_id) {
        Ok(Some(item)) => item,
        Ok(None) => {
            forget(item_id);
            return Ok(json!({"status": "item gone"}));
        }
        Err(code) => return Err(format!("load item: host error {code}")),
    };
    let text = embed::embedding_text(&item.title, &item.fields);
    if text.trim().is_empty() || embed::content_hash(&text) != job_hash {
        return Ok(json!({"status": "superseded"}));
    }
    let response = match host::ai_request(&AiRequest::embedding(embed::capped(&text))) {
        Ok(response) => response,
        Err(code) if skips(code) => return Ok(json!({"status": "no provider"})),
        Err(code) => return fail(item_id, format!("embedding request: host error {code}")),
    };
    let Ok(vector) = serde_json::from_str::<Vec<f32>>(&response.content) else {
        return fail(
            item_id,
            "the provider's answer was not a vector".to_string(),
        );
    };
    // An edit that landed while the provider answered has queued its own job:
    // this vector is already stale, so it is not stored over a newer one.
    match host::get_item(item_id) {
        Ok(Some(now)) => {
            let current = embed::embedding_text(&now.title, &now.fields);
            if embed::content_hash(&current) != job_hash {
                return Ok(json!({"status": "superseded"}));
            }
        }
        Ok(None) => {
            forget(item_id);
            return Ok(json!({"status": "item gone"}));
        }
        Err(code) => return Err(format!("reload item: host error {code}")),
    }
    match db::store_embedding(&json!({
        "table": EMBEDDINGS_TABLE,
        "item_id": item_id,
        "field_name": embed::INDEX_FIELD,
        "model": response.model,
        "vector": vector,
    })) {
        Ok(rows) if rows.is_empty() => {
            forget(item_id);
            Ok(json!({"status": "item gone"}))
        }
        Ok(_) => {
            // The vector is stored; if the state cannot be written the job
            // fails and runs again, rather than leave the item looking pending.
            mark(
                item_id,
                "indexed",
                Some(&response.model),
                Some(job_hash),
                None,
            )
            .map_err(|code| format!("record indexed state: host error {code}"))?;
            Ok(json!({"status": "indexed"}))
        }
        // Without pgvector there is no table to store into: leave the item pending.
        Err(code) if code == host_errors::ERR_SQL_FAILED && !table_readable() => {
            Ok(json!({"status": "no vector table"}))
        }
        Err(code) => fail(item_id, format!("store embedding: host error {code}")),
    }
}

/// Whether a host error from the AI call means there is nothing to embed with
/// (no provider, or the AI feature is off), not that a provider failed.
fn skips(code: i32) -> bool {
    code == host_errors::ERR_AI_NO_PROVIDER || code == host_errors::ERR_AI_DISABLED
}

/// Record a failed attempt and fail the job.
fn fail(item_id: &str, error: String) -> Result<Value, String> {
    let _ = mark(item_id, "failed", None, None, Some(&error));
    Err(error)
}

/// Whether the embedding table can be read at all from here.
fn table_readable() -> bool {
    !matches!(table_state(), TableState::Unreadable)
}

// ─── The sweep and the backfill ──────────────────────────────────────

/// Look at a page of items for ones this plugin has never seen.
///
/// Each tick takes the next page after where the last one stopped, and starts
/// over at the end, so every item is looked at in time. An item with a status
/// row is left alone unless [`needs_sweep`] says otherwise: a failed one is the
/// backfill's, so the sweep cannot queue the same failing item every tick.
#[plugin_tap]
pub fn tap_cron(_input: Value) -> Value {
    let cursor: u64 = host::variables_get(SWEEP_CURSOR, "0")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let items =
        host::query_items(&json!({"limit": SWEEP_PAGE, "offset": cursor})).unwrap_or_default();
    let next = if (items.len() as u64) < SWEEP_PAGE {
        0
    } else {
        cursor + SWEEP_PAGE
    };
    if next != cursor {
        let _ = host::variables_set(SWEEP_CURSOR, &next.to_string());
    }
    let queued = items
        .iter()
        .filter(|item| needs_sweep(item))
        .filter(|item| queue_if_text(item))
        .count();
    json!({"queued": queued})
}

/// Queue `item` when it has text to embed.
fn queue_if_text(item: &Item) -> bool {
    let text = embed::embedding_text(&item.title, &item.fields);
    !text.trim().is_empty() && queue_item(&item.id.to_string(), &embed::content_hash(&text)).is_ok()
}

/// How long a `pending` row may stand before the sweep queues the item again:
/// its job was lost, failed to queue, or was consumed with no provider to ask.
const PENDING_RETRY_SECONDS: i64 = 3600;

/// Whether the sweep should queue `item`: it has no row in the status table,
/// has been `pending` for longer than [`PENDING_RETRY_SECONDS`], or was
/// `indexed` from less than it says now ([`says_more`]). A `failed` row is left
/// alone (it is the backfill's), and a table that cannot be read counts as seen,
/// so a site without pgvector queues nothing.
fn needs_sweep(item: &Item) -> bool {
    let Ok(rows) = db::select(&json!({
        "table": STATUS_TABLE,
        "columns": ["state", "updated_at", "content_hash"],
        "where": {"item_key": item.id.to_string()},
        "limit": 1,
    })) else {
        return false;
    };
    let Some(row) = rows.first() else {
        return true;
    };
    match row["state"].as_str() {
        Some("pending") => row["updated_at"]
            .as_i64()
            .is_some_and(|at| now_seconds() - at > PENDING_RETRY_SECONDS),
        Some("indexed") => says_more(item, row["content_hash"].as_str()),
        _ => false,
    }
}

/// Whether `item`, embedded from the text of the hash `embedded`, has text
/// besides its title that is not in the embedding.
///
/// While a plugin that guards fields is missing the kernel hides every field, so
/// an item embedded then is its title alone; its fields are seen here again once
/// the plugin is back. An item that is only a title is never queued for it: that
/// is what every item looks like while the fields are hidden, and an embedding
/// made of more is kept.
fn says_more(item: &Item, embedded: Option<&str>) -> bool {
    let text = embed::embedding_text(&item.title, &item.fields);
    text != embed::embedding_text(&item.title, &Default::default())
        && embedded.is_some_and(|hash| hash != embed::content_hash(&text))
}

/// The model in use, learned by embedding a word: the answer names it.
fn active_model() -> Result<String, i32> {
    host::ai_request(&AiRequest::embedding("model probe")).map(|response| response.model)
}

/// Queue the items that are not `indexed` under `model`, up to
/// [`BACKFILL_ITEMS`] looked at, from where the last backfill stopped; it starts
/// over at the end of the items, so repeated backfills reach every item.
/// Returns how many were queued.
fn backfill(model: &str) -> usize {
    let start: u64 = host::variables_get(BACKFILL_CURSOR, "0")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut next = 0;
    let mut queued = 0;
    for page in 0..(BACKFILL_ITEMS / BACKFILL_PAGE) {
        let offset = start + page * BACKFILL_PAGE;
        let items = host::query_items(&json!({"limit": BACKFILL_PAGE, "offset": offset}))
            .unwrap_or_default();
        for item in &items {
            if !indexed_under(&item.id.to_string(), model) && queue_if_text(item) {
                queued += 1;
            }
        }
        if (items.len() as u64) < BACKFILL_PAGE {
            break;
        }
        next = offset + BACKFILL_PAGE;
    }
    let _ = host::variables_set(BACKFILL_CURSOR, &next.to_string());
    queued
}

/// Whether `item_id` is `indexed` under `model`.
fn indexed_under(item_id: &str, model: &str) -> bool {
    db::select(&json!({
        "table": STATUS_TABLE,
        "columns": ["item_key"],
        "where": {"item_key": item_id, "state": "indexed", "model": model},
        "limit": 1,
    }))
    .map(|rows| !rows.is_empty())
    .unwrap_or(false)
}

// ─── The admin screen ────────────────────────────────────────────────

/// The admin screen's routes.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::route("GET", ADMIN_PATH, "status")
            .title("Semantic search")
            .permission(ADMIN_PERMISSION)
            .parent("/admin/config/search"),
        MenuRoute::route("POST", BACKFILL_PATH, "backfill")
            .title("Embed items again")
            .permission(ADMIN_PERMISSION),
    ]
}

/// Serve one request.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "status" => status_page(None),
        "backfill" => {
            // A post that did not come from the kernel built form changes nothing.
            if request.form_values.is_none() {
                return status_page(None);
            }
            let notice = match active_model() {
                Ok(model) => format!("{} items queued to be embedded.", backfill(&model)),
                Err(code) if skips(code) => {
                    "No embedding provider is configured; nothing was queued.".to_string()
                }
                Err(code) => format!("The embedding provider failed (host error {code})."),
            };
            status_page(Some(notice))
        }
        other => ApiResponse::error(404, &format!("no such callback: {other}")),
    }
}

/// What the embedding table is, from where this plugin stands.
#[derive(Debug, PartialEq, Eq)]
enum TableState {
    /// The table is there, with this many rows at most (the probe reads one).
    Present,
    /// The table could not be read: most likely it does not exist because
    /// pgvector is not installed, though the host call fails the same way for
    /// an unrelated database error.
    Unreadable,
    /// A site's host: the table names every site, so it is not read here.
    SiteHost,
}

/// Read whether the table answers.
fn table_state() -> TableState {
    match db::select(&json!({"table": EMBEDDINGS_TABLE, "columns": ["id"], "limit": 1})) {
        Ok(_) => TableState::Present,
        Err(code) if code == host_errors::ERR_TABLE_NOT_DECLARED => TableState::SiteHost,
        Err(_) => TableState::Unreadable,
    }
}

/// How many items are in `state`, up to [`COUNT_CAP`], as text.
fn count_state(state: &str) -> String {
    let rows = db::select(&json!({
        "table": STATUS_TABLE,
        "columns": ["item_key"],
        "where": {"state": state},
        "limit": COUNT_CAP + 1,
    }))
    .unwrap_or_default();
    if rows.len() as u64 > COUNT_CAP {
        format!("{COUNT_CAP}+")
    } else {
        rows.len().to_string()
    }
}

/// The admin page.
fn status_page(notice: Option<String>) -> ApiResponse {
    let state = table_state();
    let counts = (state == TableState::Present).then(|| {
        (
            count_state("pending"),
            count_state("indexed"),
            count_state("failed"),
        )
    });
    let mut response =
        ApiResponse::themed("Semantic search", render_status(&state, counts, notice));
    if state == TableState::Present {
        response = response.with_form(json!({
            "form_id": BACKFILL_FORM,
            "action": BACKFILL_PATH,
            "title": "Embed items again",
            "description": "Queues the items that are not embedded under the model now in \
                            use, up to 500 at a time. Use it after changing the embedding \
                            model or when items failed.",
            "elements": {
                "go": {"type": "submit", "value": "Queue items", "weight": 10}
            }
        }));
    }
    response
}

/// The page body for a table state, the counts of items by embedding state
/// (pending, indexed, failed) and a notice from the last action.
fn render_status(
    state: &TableState,
    counts: Option<(String, String, String)>,
    notice: Option<String>,
) -> String {
    let (heading, detail) = match state {
        TableState::Present => (
            "pgvector is installed",
            "This plugin embeds items when they are saved and answers semantic Gather \
             filters from the embeddings stored on this site.",
        ),
        TableState::Unreadable => (
            "The embedding table could not be read",
            "Most likely the pgvector extension is not installed in this site's \
             database, so the table does not exist and semantic Gather filters match \
             nothing; a database error would look the same, so check the log. After \
             installing pgvector, run CREATE EXTENSION vector, delete this plugin's \
             rows with DELETE FROM plugin_migration WHERE plugin = 'trovato_semantic', \
             and restart Trovato: the plugin's migrations run again and create the \
             table.",
        ),
        TableState::SiteHost => (
            "Shown on the main site",
            "Embeddings name every site, so this screen reads them on the main site \
             only.",
        ),
    };
    let mut html = String::new();
    if let Some(notice) = notice {
        html.push_str(&format!("<p><strong>{}</strong></p>", escape_html(&notice)));
    }
    html.push_str(&format!(
        "<h2>{}</h2><p>{}</p>",
        escape_html(heading),
        escape_html(detail),
    ));
    if let Some((pending, indexed, failed)) = counts {
        html.push_str(&format!(
            "<ul><li>Pending: {}</li><li>Indexed: {}</li><li>Failed: {}</li></ul>",
            escape_html(&pending),
            escape_html(&indexed),
            escape_html(&failed),
        ));
    }
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(provider: &str) -> RankedCandidatesRequest {
        RankedCandidatesRequest {
            v: RANKED_CANDIDATES_REQUEST_VERSION,
            provider: provider.to_string(),
            vector: vec![0.1, 0.2],
            model: "m".to_string(),
            limit: 5,
            network_wide: false,
        }
    }

    #[test]
    fn a_request_for_this_provider_reaches_the_host_call() {
        let answer = __inner_tap_ranked_candidates(request(PLUGIN));
        assert_eq!(answer.ids, vec![host::db::STUB_SIMILARITY_ID.to_string()]);
    }

    #[test]
    fn a_request_for_another_provider_gets_no_ids() {
        let answer = __inner_tap_ranked_candidates(request("trovato_other"));
        assert!(answer.ids.is_empty());
    }

    #[test]
    fn an_unknown_wire_version_gets_no_ids() {
        let mut stale = request(PLUGIN);
        stale.v = 99;
        assert!(__inner_tap_ranked_candidates(stale).ids.is_empty());
    }

    #[test]
    fn ids_keep_the_order_and_appear_once() {
        let rows = vec![
            json!({"item_id": "b", "distance": 0.1}),
            json!({"item_id": "a", "distance": 0.2}),
            json!({"item_id": "b", "distance": 0.3}),
            json!({"distance": 0.4}),
        ];
        assert_eq!(ids_in_order(&rows), vec!["b", "a"]);
    }

    #[test]
    fn the_menu_route_asks_the_search_settings_permission() {
        let routes = __inner_tap_menu();
        assert_eq!(routes.len(), 2);
        for route in &routes {
            assert_eq!(route.permission, ADMIN_PERMISSION);
            assert_eq!(route.handler_type, "route");
        }
        assert_eq!(routes[0].path, ADMIN_PATH);
        assert_eq!(routes[1].path, BACKFILL_PATH);
    }

    #[test]
    fn the_page_says_plainly_when_pgvector_is_missing() {
        let page = render_status(&TableState::Unreadable, None, None);
        assert!(page.contains("pgvector"), "{page}");
        assert!(page.contains("DELETE FROM plugin_migration"), "{page}");
        assert!(page.contains("could not be read"), "{page}");
        assert!(render_status(&TableState::Present, None, None).contains("pgvector is installed"));
    }
}
