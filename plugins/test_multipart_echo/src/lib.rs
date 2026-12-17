//! B344 test fixture: a plugin route that answers with what a multipart post
//! handed it, so a test can show every value of a repeated field arrived
//! beside the file. It owns one route and no table, and a test that does not
//! enable it never loads it.

use trovato_sdk::prelude::*;
use trovato_sdk::types::{ApiRequest, ApiResponse, MenuRoute};

/// Declare the one route: a POST that echoes its body and files.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![MenuRoute::route("POST", "/tme/echo", "echo").title("Echo a multipart post")]
}

/// Serve one request.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "echo" => echo(&request),
        other => ApiResponse::error(404, &format!("no such callback: {other}")),
    }
}

/// Answer with the non file fields as the kernel handed them over, and the
/// file names and sizes.
fn echo(request: &ApiRequest) -> ApiResponse {
    let fields: serde_json::Value = request.json().unwrap_or(serde_json::Value::Null);
    let files: Vec<serde_json::Value> = request
        .files
        .iter()
        .map(|f| serde_json::json!({"field": f.field, "filename": f.filename, "size": f.size, "id": f.id}))
        .collect();
    ApiResponse::json(&serde_json::json!({"fields": fields, "files": files}))
        .unwrap_or_else(|_| ApiResponse::error(500, "serialize failed"))
}
