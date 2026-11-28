//! The people directory: `/people` lists active accounts, filtered and
//! sorted by their public account fields (B292).
//!
//! Gated the same way reading another account's profile is
//! (`routes::user_profile::ACCESS_USER_PROFILES`): a listing is a read of
//! many accounts at once, so it asks no less of a viewer than reading one
//! does.

use std::collections::HashMap;

use axum::Router;
use axum::extract::{Query, State};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use tower_sessions::Session;

use crate::content::people_directory::{self, DirectoryQuery};
use crate::state::AppState;

use super::helpers::{get_user_context, inject_site_context, render_forbidden, render_server_error};
use super::user_profile::ACCESS_USER_PROFILES;

/// One page of accounts.
const PAGE_SIZE: i64 = 25;

/// GET /people
async fn directory(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let viewer = get_user_context(&session, &state).await;
    if !(viewer.is_admin() || viewer.has_permission(ACCESS_USER_PROFILES)) {
        return render_forbidden("You are not authorized to access this page.");
    }

    let fields = people_directory::directory_fields();
    let filters: Vec<(String, String)> = fields
        .iter()
        .filter_map(|f| {
            let value = params.get(&f.def.field_name)?.trim();
            (!value.is_empty()).then(|| (f.def.field_name.clone(), value.to_string()))
        })
        .collect();
    let sort = params.get("sort").cloned();
    let descending = params.get("order").map(String::as_str) == Some("desc");
    let page: i64 = params
        .get("page")
        .and_then(|p| p.parse().ok())
        .filter(|p| *p > 0)
        .unwrap_or(1);

    let query = DirectoryQuery {
        filters,
        sort,
        descending,
        limit: PAGE_SIZE,
        offset: (page - 1) * PAGE_SIZE,
    };
    let result = match people_directory::search(state.db(), &query).await {
        Ok(page) => page,
        Err(e) => {
            tracing::error!(error = %e, "failed to search the people directory");
            return render_server_error("The people directory could not be loaded.");
        }
    };

    let accounts: Vec<serde_json::Value> = result
        .accounts
        .iter()
        .map(|a| {
            serde_json::json!({
                "id": a.id,
                "name": a.name,
                "url": format!("/user/{}", a.id),
                "fields": a.fields,
            })
        })
        .collect();
    let field_options: Vec<serde_json::Value> = fields
        .iter()
        .map(|f| {
            serde_json::json!({
                "name": f.def.field_name,
                "label": f.def.label,
                "value": query.filters.iter().find(|(n, _)| n == &f.def.field_name).map(|(_, v)| v.clone()).unwrap_or_default(),
            })
        })
        .collect();

    let mut context = tera::Context::new();
    context.insert("accounts", &accounts);
    context.insert("fields", &field_options);
    context.insert("sort", &query.sort);
    context.insert("descending", &descending);
    context.insert("page", &page);
    context.insert("total", &result.total);
    context.insert(
        "total_pages",
        &((result.total + PAGE_SIZE - 1) / PAGE_SIZE).max(1),
    );
    inject_site_context(&state, &session, &mut context, "/people").await;

    match state.theme().tera().render("people/directory.html", &context) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the people directory");
            render_server_error("The people directory could not be displayed.")
        }
    }
}

pub fn router() -> Router<AppState> {
    Router::new().route("/people", get(directory))
}
