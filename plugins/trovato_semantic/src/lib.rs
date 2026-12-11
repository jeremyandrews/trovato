//! Semantic search for Trovato.
//!
//! This plugin owns the embedding tables, `item_embeddings` and
//! `item_embed_status`, and answers semantic Gather filters from them.
//!
//! # Flow
//!
//! A Gather filter that names this provider (the `semantic_similarity`
//! operator, or `{"ranked": "trovato_semantic"}`) is resolved in two steps. The
//! kernel embeds the filter's text with the site's embedding provider, so the
//! plugin needs no network access and no AI interface. It then calls
//! `tap_ranked_candidates` on this plugin alone, with the vector. The plugin
//! runs the similarity query through the kernel's `db.similarity-search` host
//! call, which refuses any table this plugin does not own and scopes the search
//! to the request's blog, and answers the item ids nearest the vector, best
//! first.
//!
//! The ids only narrow a Gather. Item access applies to every row it lists, as
//! for any other filter, so a provider can never show a row the viewer may not
//! see.
//!
//! With this plugin disabled a semantic filter fails loudly: an administrator
//! sees an error naming this plugin, and everyone else sees no rows.
//!
//! # What stays in the kernel
//!
//! The kernel still writes the embeddings (on save, and the embed sweep), and
//! the embedding policy, the backfill and the status counts that drive that
//! write path stay with it until the writes move.

use serde_json::json;
use trovato_sdk::host::{self, db};
use trovato_sdk::host_errors;
use trovato_sdk::plugin_tap;
use trovato_sdk::render::escape_html;
use trovato_sdk::types::{
    ApiRequest, ApiResponse, MenuRoute, RANKED_CANDIDATES_REQUEST_VERSION, RankedCandidatesRequest,
    RankedCandidatesResponse,
};

/// This plugin's name: the provider it answers for, and the log trail.
const PLUGIN: &str = "trovato_semantic";

/// The table the similarity query ranks.
const EMBEDDINGS_TABLE: &str = "item_embeddings";

/// The admin screen's path.
const ADMIN_PATH: &str = "/admin/config/search/semantic";

/// The permission the screen asks, the one the search settings screen takes.
const ADMIN_PERMISSION: &str = "administer site";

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

/// The admin screen's route.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::route("GET", ADMIN_PATH, "status")
            .title("Semantic search")
            .permission(ADMIN_PERMISSION)
            .parent("/admin/config/search"),
    ]
}

/// Serve one request.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "status" => status_page(),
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
    /// A blog's host: the table names every blog, so it is not read here.
    BlogHost,
}

/// Read whether the table answers.
fn table_state() -> TableState {
    match db::select(&json!({"table": EMBEDDINGS_TABLE, "columns": ["id"], "limit": 1})) {
        Ok(_) => TableState::Present,
        Err(code) if code == host_errors::ERR_TABLE_NOT_DECLARED => TableState::BlogHost,
        Err(_) => TableState::Unreadable,
    }
}

/// The admin page.
fn status_page() -> ApiResponse {
    ApiResponse::themed("Semantic search", render_status(&table_state()))
}

/// The page body for a table state.
fn render_status(state: &TableState) -> String {
    let (heading, detail) = match state {
        TableState::Present => (
            "pgvector is installed",
            "Semantic Gather filters are answered by this plugin from the embeddings \
             stored on this site.",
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
        TableState::BlogHost => (
            "Shown on the network host",
            "Embeddings name every blog, so this screen reads them on the network host \
             only.",
        ),
    };
    format!(
        "<h2>{}</h2><p>{}</p><p>Embeddings are still written by the kernel. Their \
         state is at <a href=\"/admin/embed/status\">{}</a>.</p>",
        escape_html(heading),
        escape_html(detail),
        escape_html("/admin/embed/status"),
    )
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
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].path, ADMIN_PATH);
        assert_eq!(routes[0].permission, ADMIN_PERMISSION);
        assert_eq!(routes[0].handler_type, "route");
    }

    #[test]
    fn the_page_says_plainly_when_pgvector_is_missing() {
        let page = render_status(&TableState::Unreadable);
        assert!(page.contains("pgvector"), "{page}");
        assert!(page.contains("DELETE FROM plugin_migration"), "{page}");
        assert!(page.contains("could not be read"), "{page}");
        assert!(render_status(&TableState::Present).contains("pgvector is installed"));
    }
}
