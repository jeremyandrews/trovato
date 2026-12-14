#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The router guard (B419d): every kernel route under `/api/` is an adapter
//! over a registered tool, or is on the reviewed allowlist
//! (`trovato_kernel::tools::surface_allowlist`), or is on the `pending` list of
//! routes not yet ported. A new JSON route that is none of these fails here.
//!
//! No database: the route declarations the router is built from are the whole
//! input (the served-paths test in `plugin_api_test.rs` requests every listed
//! path, so the declarations are the router).

use std::collections::BTreeSet;

use trovato_kernel::routes::api_v1::kernel_api;
use trovato_kernel::tools::surface_allowlist::ALLOWED;
use trovato_kernel::tools::{Effect, registry};

fn routes() -> Vec<(String, String, Option<String>)> {
    kernel_api()
        .docs()
        .into_iter()
        .map(|d| (d.method, d.path, d.tool))
        .collect()
}

#[test]
fn every_api_route_is_an_adapter_or_on_the_allowlist() {
    let allowed: BTreeSet<(&str, &str)> = ALLOWED.iter().map(|(m, p, _)| (*m, *p)).collect();
    let pending: BTreeSet<(&str, &str)> = PENDING.iter().copied().collect();
    let mut offenders = Vec::new();
    let mut adapters = 0;
    for (method, path, tool) in routes() {
        if !path.starts_with("/api/") {
            continue;
        }
        match tool {
            Some(name) => {
                adapters += 1;
                assert!(
                    registry().get(&name).is_some(),
                    "{method} {path} names the tool {name}, which is not registered"
                );
            }
            None => {
                let key = (method.as_str(), path.as_str());
                if !allowed.contains(&key) && !pending.contains(&key) {
                    offenders.push(format!("{method} {path}"));
                }
            }
        }
    }
    println!("adapters: {adapters}");
    println!("kernel tools: {}", registry().names().len());
    println!("allowlist:");
    for (method, path, reason) in ALLOWED {
        println!("  {method} {path}: {reason}");
    }
    println!("pending ({}):", PENDING.len());
    println!("unlisted: {offenders:#?}");
    for (method, path) in PENDING {
        println!("  {method} {path}");
    }
    assert!(
        offenders.is_empty(),
        "these routes under /api/ are neither a tool adapter nor on the allowlist \
         (declare them with ApiRoutes::tool, or add a reviewed entry to \
         tools/surface_allowlist.rs): {offenders:#?}"
    );
}

#[test]
fn the_allowlist_and_the_pending_list_hold_only_served_routes_that_are_not_adapters() {
    let served = routes();
    for (method, path, reason) in ALLOWED {
        assert!(
            reason.len() > 20,
            "{method} {path} needs a reason a reviewer would accept"
        );
        let entry = served.iter().find(|(m, p, _)| m == method && p == path);
        let Some((_, _, tool)) = entry else {
            panic!("the allowlist names {method} {path}, which is not served");
        };
        assert!(tool.is_none(), "{method} {path} is an adapter: unlist it");
    }
    for (method, path) in PENDING {
        let entry = served.iter().find(|(m, p, _)| m == method && p == path);
        let Some((_, _, tool)) = entry else {
            panic!("pending names {method} {path}, which is not served");
        };
        assert!(
            tool.is_none(),
            "{method} {path} is an adapter now: take it off the pending list"
        );
    }
    let both: Vec<_> = PENDING
        .iter()
        .filter(|(m, p)| ALLOWED.iter().any(|(am, ap, _)| am == m && ap == p))
        .collect();
    assert!(both.is_empty(), "on both lists: {both:?}");
}

/// A GET adapter calls a read tool; any other method calls a tool that is
/// not a read, except the reads a body is needed to ask.
#[test]
fn an_adapter_method_fits_its_tools_effect() {
    for (method, path, tool) in routes() {
        let Some(name) = tool else { continue };
        let tool = registry().get(&name).unwrap();
        if method == "GET" {
            assert_eq!(tool.effect(), Effect::Read, "{method} {path} calls {name}");
        }
        if method == "DELETE" {
            assert_ne!(tool.effect(), Effect::Read, "{method} {path} calls {name}");
        }
    }
}

/// An adapter holds no logic: a route file that declares adapters has no
/// handler function of its own (the one adapter, and the one place a tool's
/// answer becomes HTTP, is `routes/api_tools.rs`).
#[test]
fn a_file_of_adapters_declares_no_handler() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/routes");
    let mut checked = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") || path.ends_with("api_tools.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let production = source.split("#[cfg(test)]").next().unwrap();
        if !production.contains(".tool(") || production.contains("pub fn tool(") {
            continue;
        }
        checked.push(path.file_name().unwrap().to_string_lossy().to_string());
        for forbidden in [
            "async fn ",
            "require_permission",
            "require_login",
            "require_admin",
            "state.db()",
            "sqlx::",
            "user_context_for",
        ] {
            assert!(
                !production.contains(forbidden),
                "{} is a file of adapters and must not contain `{forbidden}`",
                path.display()
            );
        }
    }
    assert!(!checked.is_empty(), "no adapter file found to check");
    println!("adapter files: {checked:?}");
}

/// Routes not yet ported to a tool: `(method, path)`. The guard prints this
/// list and requires every entry to be a served route that is not an adapter,
/// so an entry leaves the list the day its route becomes one.
const PENDING: &[(&str, &str)] = &[
    ("GET", "/api/v1/items/autocomplete"),
    ("GET", "/api/v1/tags/autocomplete"),
    ("GET", "/api/v1/media/browse"),
    ("GET", "/api/v1/page-builder/components"),
    ("POST", "/api/v1/page-builder/preview"),
    ("GET", "/api/v1/content-types"),
    ("GET", "/api/v1/items"),
    ("GET", "/api/v1/items/{type}"),
    ("GET", "/api/v1/item/{id}"),
    ("GET", "/api/v1/queue/dlq"),
    ("POST", "/api/v1/queue/dlq/{id}/requeue"),
    ("POST", "/api/v1/queue/dlq/{id}/delete"),
    ("GET", "/api/v1/search"),
    ("POST", "/api/v1/search/log"),
    ("POST", "/api/v1/search/expand"),
    ("POST", "/api/v1/search/summarize"),
    ("POST", "/api/v1/search/followup"),
    ("GET", "/api/v1/queries"),
    ("GET", "/api/v1/query/{query_id}"),
    ("GET", "/api/v1/query/{query_id}/execute"),
    ("POST", "/api/v1/gather/query"),
    ("POST", "/api/v1/gather/{query_id}/export"),
    ("GET", "/api/v1/gather-export/{id}/download"),
    ("POST", "/api/v1/batch"),
    ("GET", "/api/v1/batch/{id}"),
    ("POST", "/api/v1/batch/{id}/cancel"),
    ("DELETE", "/api/v1/batch/{id}"),
    ("POST", "/api/v1/tokens"),
    ("GET", "/api/v1/tokens"),
    ("DELETE", "/api/v1/tokens/{id}"),
    ("POST", "/api/v1/ai/assist"),
    ("GET", "/api/v1/categories"),
    ("POST", "/api/v1/category"),
    ("GET", "/api/v1/category/{id}"),
    ("PUT", "/api/v1/category/{id}"),
    ("DELETE", "/api/v1/category/{id}"),
    ("GET", "/api/v1/category/{id}/tags"),
    ("GET", "/api/v1/category/{id}/roots"),
    ("POST", "/api/v1/tag"),
    ("GET", "/api/v1/tag/{id}"),
    ("PUT", "/api/v1/tag/{id}"),
    ("DELETE", "/api/v1/tag/{id}"),
    ("GET", "/api/v1/tag/{id}/parents"),
    ("PUT", "/api/v1/tag/{id}/parents"),
    ("GET", "/api/v1/tag/{id}/children"),
    ("GET", "/api/v1/tag/{id}/ancestors"),
    ("GET", "/api/v1/tag/{id}/descendants"),
    ("GET", "/api/v1/tag/{id}/breadcrumb"),
    ("GET", "/api/v1/item/{id}/comments"),
    ("POST", "/api/v1/item/{id}/comments"),
    ("GET", "/api/v1/comment/{id}"),
    ("PUT", "/api/v1/comment/{id}"),
    ("DELETE", "/api/v1/comment/{id}"),
    ("POST", "/api/v1/lock/heartbeat"),
    ("POST", "/api/v1/lock/break"),
    ("POST", "/api/v1/lock/release"),
    ("GET", "/api/v1/redirects"),
    ("POST", "/api/v1/redirect"),
    ("GET", "/api/v1/redirect/{id}"),
    ("PUT", "/api/v1/redirect/{id}"),
    ("DELETE", "/api/v1/redirect/{id}"),
    ("POST", "/api/v1/block-editor/upload"),
    ("POST", "/api/v1/block-editor/preview"),
];

/// The guard covers plugin routes too, with no plugin allowlist (B419e): a
/// plugin route that serves JSON (`handler_type = "api"`) is refused when the
/// menu registry is built, with a reason, and a page route is served.
#[test]
fn a_plugin_json_route_that_is_not_a_tool_is_refused() {
    use trovato_kernel::menu::MenuRegistry;
    let menus = serde_json::json!([
        {"path": "/w/data", "title": "Data", "handler_type": "api", "callback": "data", "method": "GET"},
        {"path": "/w/page", "title": "Page", "handler_type": "page", "callback": "page", "method": "GET"},
    ]);
    let registry = MenuRegistry::from_tap_results(vec![("widgets".to_string(), menus.to_string())]);
    let served: Vec<&str> = registry.all().map(|m| m.path.as_str()).collect();
    assert!(!served.contains(&"/w/data"), "{served:?}");
    assert!(served.contains(&"/w/page"), "{served:?}");
    let refused = registry.rejections();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].plugin, "widgets");
    assert!(refused[0].reason.contains("tap_tools"), "{refused:?}");
}

/// No source file of the kernel, the SDK or a plugin mentions a removed tap or
/// type (the upgrade notes and the changelog say what was removed).
#[test]
fn the_removed_taps_are_gone_from_the_source() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut hits = Vec::new();
    for dir in ["crates", "plugins"] {
        scan(&root.join(dir), &mut hits);
    }
    assert!(hits.is_empty(), "removed names still in source: {hits:#?}");
}

fn scan(dir: &std::path::Path, hits: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if path.is_dir() {
            if name != "target" && name != ".git" && name != "node_modules" {
                scan(&path, hits);
            }
        } else if path.ends_with("tools_surface_guard_test.rs") {
            continue;
        } else if let Ok(text) = std::fs::read_to_string(&path) {
            for needle in [
                concat!("tap", "_api"),
                concat!("tap_assistant", "_tool"),
                concat!("AssistantTool", "Kind"),
            ] {
                if text.contains(needle) {
                    hits.push(format!("{} mentions {needle}", path.display()));
                }
            }
        }
    }
}
