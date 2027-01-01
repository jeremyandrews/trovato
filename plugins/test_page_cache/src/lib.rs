//! B644 fixture: a public page built from this plugin's own table and
//! variable, and a tool that writes them through each `db` host function.
//!
//! `page_cache_purge_test` stores `/tpc/show` in the page cache, has the tool
//! write, and checks that the next anonymous request renders again.

use trovato_sdk::host;
use trovato_sdk::prelude::*;
use trovato_sdk::render::escape_html;
use trovato_sdk::types::{ApiRequest, ApiResponse, MenuRoute};

const TOOL_WRITE: &str = "test_page_cache_write";
const TABLE: &str = "tpc_row";
const GREETING: &str = "greeting";

/// The public page.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![MenuRoute::route("GET", "/tpc/show", "show").title("Page cache fixture")]
}

/// Serve the page: the greeting, then every row whose slug starts with the
/// `prefix` query parameter.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "show" => show(&request),
        other => ApiResponse::error(404, &format!("no such callback: {other}")),
    }
}

fn show(request: &ApiRequest) -> ApiResponse {
    let prefix = request
        .query
        .get("prefix")
        .cloned()
        .unwrap_or_default();
    let greeting = host::variables_get(GREETING, "none").unwrap_or_else(|_| "error".into());
    let rows = host::query_raw(
        "SELECT slug, body FROM tpc_row WHERE starts_with(slug, $1) ORDER BY slug",
        &[serde_json::json!(prefix)],
    )
    .unwrap_or_else(|_| "[]".into());
    let rows: Vec<serde_json::Value> = serde_json::from_str(&rows).unwrap_or_default();
    let mut html = format!("<p id=\"greeting\">{}</p><ul>", escape_html(&greeting));
    for row in rows {
        html.push_str(&format!(
            "<li>{}: {}</li>",
            escape_html(row["slug"].as_str().unwrap_or_default()),
            escape_html(row["body"].as_str().unwrap_or_default())
        ));
    }
    html.push_str("</ul>");
    ApiResponse::themed("Page cache fixture", html)
}

/// The one write tool.
#[plugin_tap]
pub fn tap_tools() -> Vec<ToolDeclaration> {
    vec![ToolDeclaration::write(
        TOOL_WRITE,
        "Write the fixture's data",
        "Write a row or the greeting through one db host function.",
        "administer site",
    )]
}

/// Write through the host function `op` names.
#[plugin_tap]
pub fn tap_tool(request: ToolRequest) -> ToolResponse {
    if request.tool != TOOL_WRITE {
        return ToolResponse::not_found("no such tool");
    }
    let input = &request.input;
    let op = input["op"].as_str().unwrap_or_default();
    let slug = input["slug"].as_str().unwrap_or_default().to_string();
    let body = input["body"].as_str().unwrap_or_default().to_string();
    let row = serde_json::json!({ "slug": slug, "body": body });
    let key = serde_json::json!({ "slug": slug });
    let written: Result<(), i32> = match op {
        "insert" => host::db::insert(TABLE, &row).map(|_| ()),
        "update" => host::db::update(TABLE, &serde_json::json!({ "body": body }), &key).map(|_| ()),
        "delete" => host::db::delete(TABLE, &key).map(|_| ()),
        "upsert" => host::db::upsert(TABLE, &row, &serde_json::json!({ "target": ["slug"] }))
            .map(|_| ()),
        "insert_many" => host::db::insert_many(TABLE, &[row]).map(|_| ()),
        "batch" => host::db::batch(&[serde_json::json!({
            "op": "upsert", "table": TABLE, "data": row, "conflict": { "target": ["slug"] }
        })])
        .map(|_| ()),
        // A batch whose guard matches no row: the whole batch rolls back.
        "batch_rollback" => host::db::batch(&[
            serde_json::json!({
                "op": "upsert", "table": TABLE, "data": row, "conflict": { "target": ["slug"] }
            }),
            serde_json::json!({
                "op": "delete", "table": TABLE, "where": { "slug": "no such row, ever" },
                "guard": true
            }),
        ])
        .map(|_| ()),
        "execute_raw" => host::execute_raw(
            "UPDATE tpc_row SET body = $2 WHERE slug = $1",
            &[serde_json::json!(slug), serde_json::json!(body)],
        )
        .map(|_| ()),
        "variable" => host::variables_set(GREETING, &body),
        other => return ToolResponse::invalid(format!("no such op: {other}")),
    };
    match written {
        Ok(()) => ToolResponse::output(serde_json::json!({ "written": true })),
        Err(code) => ToolResponse::output(serde_json::json!({ "written": false, "code": code })),
    }
}
