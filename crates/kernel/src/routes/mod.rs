//! HTTP route handlers.

pub mod account;
pub mod admin;
pub mod admin_access_rules;
pub mod admin_ai_assistant;
pub mod admin_ai_budget;
pub mod admin_ai_chat;
pub mod admin_ai_profile;
pub mod admin_ai_provider;
pub mod admin_ai_switch;
pub mod admin_alias;
pub mod admin_appearance;
mod admin_audit;
pub mod admin_config;
pub mod admin_confirm;
pub mod admin_content;
pub mod admin_content_type;
pub mod admin_customise;
pub mod admin_dashboard;
#[cfg(test)]
mod admin_design_tests;
pub mod admin_field_access;
pub mod admin_form;
pub mod admin_image_style;
pub mod admin_language;
pub mod admin_list;
pub mod admin_mail;
pub mod admin_menu;
pub mod admin_nav;
pub mod admin_network;
pub mod admin_pathauto;
pub mod admin_performance;
pub mod admin_proposals;
pub mod admin_queue;
pub mod admin_record_type;
pub mod admin_redirect;
pub mod admin_reports;
pub mod admin_search;
pub mod admin_search_index;
pub mod admin_search_report;
pub mod admin_security;
pub mod admin_shell;
pub mod admin_site_plugins;
mod admin_site_settings;
pub mod admin_stage;
pub mod admin_stage_publish;
pub mod admin_taxonomy;
pub mod admin_text_format;
pub mod admin_theme_images;
pub mod admin_timers;
mod admin_trail;
pub mod admin_translation;
mod admin_type_rules;
pub mod admin_user;
pub mod admin_webhook;
pub mod admin_who_can;
pub mod api;
pub mod api_ai_assist;
pub mod api_chat;
pub mod api_search;
pub mod api_stage;
pub mod api_token;
pub mod api_tools;
pub mod api_v1;
pub mod assistant;
pub mod auth;
pub mod batch;
pub mod category;
pub mod comment;
pub(crate) mod comment_fields;
pub mod cron;
pub(crate) mod external_login;
pub mod feed;
pub mod file;
pub mod flash;
pub mod front;
pub mod gather;
pub mod gather_admin;
pub mod gather_export;
pub mod gather_routes;
pub mod health;
pub mod helpers;
pub mod image_style;
pub mod inbound;
pub mod install;
pub mod item;
pub mod item_form;
pub mod item_media;
pub mod item_tasks;
pub(crate) mod linked_accounts;
pub mod live;
pub mod live_blocks;
pub mod lock;
pub mod mail_preference;
pub mod mail_webhook;
pub mod mcp;
pub mod media_admin;
pub mod media_library;
pub mod metrics;
pub mod oauth;
pub mod oauth_pages;
pub mod owned_vocabulary;
pub mod password_reset;
pub mod plugin_admin;
pub mod plugin_api;
pub mod recovery;
pub mod route_metadata;
pub(crate) mod routing;
pub mod search;
pub mod sessions;
pub mod sign_in;
pub mod sitemap;
mod sitemap_index;
pub(crate) mod sitemap_items;
mod sitemap_pages;
pub mod stage_ui;
pub mod static_files;
#[cfg(test)]
mod template_script_tests;
pub mod tenant_domain;
pub mod theme_sheet;
pub mod tile_admin;
mod translation_home;
pub mod two_factor;
pub mod user_data_export;
pub mod user_delete;
pub mod user_profile;
mod user_profile_form;
pub mod votes;
pub mod web_tool;
pub mod webauthn;

use axum::Router;

use crate::state::AppState;

/// Generate a middleware function that returns 404 when the named plugin is disabled.
macro_rules! plugin_gate {
    ($fn_name:ident, $plugin:expr) => {
        async fn $fn_name(
            axum::extract::State(state): axum::extract::State<AppState>,
            req: axum::extract::Request,
            next: axum::middleware::Next,
        ) -> axum::response::Response {
            use axum::response::IntoResponse;
            if state.is_plugin_enabled($plugin) {
                next.run(req).await
            } else if state.is_network_enabled($plugin) {
                // Enabled, but not run by this site (hosted tenancy part
                // 10): the answer of a path nothing serves, naming no plugin.
                crate::routes::helpers::render_not_found()
            } else {
                crate::error::AppError::with_status(
                    axum::http::StatusCode::NOT_FOUND,
                    format!("Plugin '{}' is not enabled.", $plugin),
                )
                .into_response()
            }
        }
    };
}

plugin_gate!(gate_categories, crate::plugin::names::CATEGORIES);
plugin_gate!(gate_comments, crate::plugin::names::COMMENTS);
plugin_gate!(
    gate_content_translation,
    crate::plugin::names::CONTENT_TRANSLATION
);
plugin_gate!(gate_image_styles, crate::plugin::names::IMAGE_STYLES);
plugin_gate!(gate_external_login, crate::plugin::names::OIDC_LOGIN);
plugin_gate!(gate_oauth2, crate::plugin::names::OAUTH2);
plugin_gate!(gate_audit_log, crate::plugin::names::AUDIT_LOG);
plugin_gate!(gate_redirects, crate::plugin::names::REDIRECTS);
plugin_gate!(gate_webhooks, crate::plugin::names::WEBHOOKS);

/// Plugin names that are runtime-gated in [`gated_plugin_routes`], or, for
/// their JSON routes, by [`api::ApiRoutes::plugin`].
///
/// Must be kept in sync with [`crate::plugin::gate::GATED_ROUTE_PLUGINS`].
/// A unit test in `plugin::gate` enforces this invariant.
pub(crate) const RUNTIME_GATED_NAMES: &[&str] = &[
    crate::plugin::names::CATEGORIES,
    crate::plugin::names::COMMENTS,
    crate::plugin::names::CONTENT_LOCKING,
    crate::plugin::names::CONTENT_TRANSLATION,
    crate::plugin::names::IMAGE_STYLES,
    crate::plugin::names::OIDC_LOGIN,
    crate::plugin::names::OAUTH2,
    crate::plugin::names::BLOCK_EDITOR,
    crate::plugin::names::AUDIT_LOG,
    crate::plugin::names::REDIRECTS,
    crate::plugin::names::WEBHOOKS,
];

/// The kernel's own routes, the ones `trovato serve` answers before the live
/// routes (`live`): what the server mounts, and what `trovato plugin list`
/// checks the plugin routes against.
pub fn kernel_router(state: &AppState) -> Router<AppState> {
    Router::new()
        .merge(front::router())
        .merge(install::router())
        .merge(auth::router())
        .merge(user_delete::router())
        .merge(admin::router())
        .merge(password_reset::router())
        .merge(mail_webhook::router())
        .merge(webauthn::router())
        .merge(two_factor::router())
        .merge(sessions::router())
        .merge(recovery::router())
        .merge(health::router())
        .merge(item::router())
        .merge(media_library::router())
        .merge(media_admin::router())
        .merge(gather::router())
        .merge(gather_admin::router())
        .merge(plugin_admin::router())
        .merge(search::router())
        .merge(cron::router())
        .merge(file::router(state.files().upload_body_limit()))
        .merge(metrics::router())
        .merge(api_token::router())
        .merge(mcp::router(state))
        // The AI Assistant's themed page (its API routes are in api_v1).
        .merge(assistant::router())
        // Every kernel JSON route, under /api/v1, with the deprecated aliases.
        .merge(api_v1::router(state))
        .merge(tile_admin::router())
        .merge(static_files::router())
        .merge(sitemap::router())
        // The reverse-proxy certificate-authorization endpoint (BG4 part a).
        .merge(tenant_domain::router())
        // Plugin-gated routes — runtime middleware returns 404 when disabled.
        .merge(gated_plugin_routes(state))
}

/// Build the router fragment for plugin-gated routes.
///
/// Each gated plugin is listed in [`crate::plugin::gate::GATED_ROUTE_PLUGINS`].
/// This function is the **single source of truth** for which routes are
/// runtime-gated; both the binary (`main.rs`) and integration tests call it,
/// so adding a new gated plugin only requires updating this function
/// (and the `GATED_ROUTE_PLUGINS` documentation constant).
///
/// All routes are always registered. Per-plugin middleware checks the enabled
/// state at request time and returns 404 for disabled plugins.
pub fn gated_plugin_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .merge(
            admin::category_admin_router()
                .merge(category::router())
                .route_layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    gate_categories,
                )),
        )
        .merge(
            admin::comment_admin_router()
                .merge(comment::router())
                .route_layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    gate_comments,
                )),
        )
        .merge(
            admin_translation::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                gate_content_translation,
            )),
        )
        .merge(
            image_style::router()
                .merge(admin_image_style::router())
                .route_layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    gate_image_styles,
                )),
        )
        .merge(
            external_login::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                gate_external_login,
            )),
        )
        .merge(oauth::router().merge(oauth_pages::router()).route_layer(
            axum::middleware::from_fn_with_state(state.clone(), gate_oauth2),
        ))
        .merge(
            admin_audit::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                gate_audit_log,
            )),
        )
        .merge(
            admin_redirect::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                gate_redirects,
            )),
        )
        .merge(
            admin_webhook::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                gate_webhooks,
            )),
        )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    /// Every `routes::*::router()` is reachable from `main.rs`.
    ///
    /// A module with a `router()` nobody merges is a set of handlers no request
    /// can reach, and documentation that names its paths describes a site that
    /// does not exist (`admin_ai_features` was exactly that). A module counts as
    /// mounted when `main.rs`, this file (whose `gated_plugin_routes` `main.rs`
    /// merges), or an already-mounted module calls `<module>::router()`.
    #[test]
    fn every_router_is_mounted() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut modules: BTreeMap<String, String> = BTreeMap::new();
        for entry in std::fs::read_dir(src.join("routes")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let name = path.file_stem().unwrap().to_str().unwrap().to_string();
            modules.insert(name, std::fs::read_to_string(&path).unwrap());
        }
        let with_router: BTreeSet<&String> = modules
            .iter()
            .filter(|(name, text)| {
                name.as_str() != "mod" && text.contains("pub fn router() -> Router<AppState>")
            })
            .map(|(name, _)| name)
            .collect();

        let mut sources = vec![
            std::fs::read_to_string(src.join("main.rs")).unwrap(),
            modules["mod"].clone(),
        ];
        let mut mounted: BTreeSet<&String> = BTreeSet::new();
        loop {
            let before = mounted.len();
            for name in &with_router {
                let call = format!("{name}::router()");
                if !mounted.contains(name) && sources.iter().any(|s| s.contains(&call)) {
                    mounted.insert(name);
                    sources.push(modules[*name].clone());
                }
            }
            if mounted.len() == before {
                break;
            }
        }

        let unmounted: Vec<&&String> = with_router.difference(&mounted).collect();
        assert!(
            unmounted.is_empty(),
            "routes with a router() that nothing mounts: {unmounted:?}"
        );
    }
}
