//! BG15v fixture: entries of the main navigation and one account link, each of them served.
//!
//! - `/test-main-entries/page` needs [`PERM_PAGE`];
//! - `/test-main-entries/page/under` is public and sits under it;
//! - `/test-main-entries/last` is public, and last;
//! - `/test-main-entries/account` is public and sits in the account links, under `/user`;
//! - `/test-main-entries/apart` is a route the plugin keeps out of menus.

use trovato_sdk::prelude::*;
use trovato_sdk::types::{ApiRequest, ApiResponse, MenuRoute};

/// The permission the gated entry requires.
pub const PERM_PAGE: &str = "see test main page";

/// Declare the permission the gated entry requires.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        PERM_PAGE,
        "See the gated test entry in the main navigation",
    )]
}

/// Register the entries.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::route("GET", "/test-main-entries/page", "page")
            .title("Test main page")
            .permission(PERM_PAGE)
            .weight(5)
            .visible(),
        MenuRoute::route("GET", "/test-main-entries/page/under", "under")
            .title("Test main under")
            .parent("/test-main-entries/page")
            .visible(),
        MenuRoute::route("GET", "/test-main-entries/last", "last")
            .title("Test main last")
            .weight(6)
            .visible(),
        MenuRoute::route("GET", "/test-main-entries/account", "account")
            .title("Test main account")
            .parent("/user")
            .weight(8)
            .visible(),
        MenuRoute::route("GET", "/test-main-entries/apart", "apart").title("Test main apart"),
    ]
}

/// Serve each page: its name.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    ApiResponse::themed(
        "Test main entries",
        format!("<p>The page {}.</p>", request.callback),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_entry_is_kept_out_of_menus() {
        let entries = __inner_tap_menu();
        let kept_out: Vec<&str> = entries
            .iter()
            .filter(|e| !e.visible)
            .map(|e| e.path.as_str())
            .collect();
        assert_eq!(kept_out, ["/test-main-entries/apart"]);
    }
}
