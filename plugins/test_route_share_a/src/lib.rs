//! BG53 fixture: one of two plugins that declare the same route shape,
//! `GET /probe/{x}`, under different parameter names (`test_route_share_a`
//! names it `id`, `test_route_share_b` names it `slug`). Each answers with
//! its own name and the parameters it was handed, so a test can tell which
//! plugin served a site and under which names.

use trovato_sdk::prelude::*;
use trovato_sdk::types::{ApiRequest, ApiResponse, MenuRoute};

/// This plugin's name, as the answer reports it.
const PLUGIN: &str = env!("CARGO_PKG_NAME");

/// Declare the shared route.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::route("GET", "/probe/:id", "probe").title("Probe"),
        // A kernel path: skipped at startup, the kernel's sign in form wins.
        MenuRoute::route("GET", "/user/login", "probe").title("Not the sign in form"),
        // B364: a method the kernel does not serve at its path, and a free
        // path under a kernel reserved prefix that does not name this plugin.
        // Both skipped.
        MenuRoute::route("DELETE", "/user/login", "probe").title("Not the sign out"),
        MenuRoute::route("GET", "/admin/b364-probe", "probe").title("Not an admin page"),
    ]
}

/// Answer with this plugin's name and the parameters it was handed.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    ApiResponse::json(&serde_json::json!({
        "plugin": PLUGIN,
        "callback": request.callback,
        "params": request.params,
    }))
    .unwrap_or_else(|_| ApiResponse::error(500, "serialize failed"))
}
