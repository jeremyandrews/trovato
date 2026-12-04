//! `GET /_theme/{sha256}.css`: a blog's compiled theme settings (themes part
//! (c), `docs/design/themes.md`, "Compilation (part (c))").
//!
//! The blog is the one the request's host resolved to (its render scope),
//! never one named by the URL: the hash only says which bytes the page
//! expected. The blog's current hash is served `public, max-age=31536000,
//! immutable`; any other well formed name gets the blog's current sheet as
//! `private, max-age=300`, and a name that is not 64 lowercase hex
//! characters and `.css` is 404. The handler never touches the session; if a
//! layer outside it adds `Set-Cookie` anyway, the edge cache layer sends
//! `private, max-age=300` instead (`middleware::edge_cache`,
//! [`CacheControlIfSetsCookie`]).

use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, Response, StatusCode, header},
    routing::get,
};

use crate::middleware::edge_cache::CacheControlIfSetsCookie;
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::state::AppState;
use crate::theme::compile::{COMPILER, hash_of_file_name};
use crate::theme::sheet::{PRIVATE, Recompiled};

/// The route's path prefix, reserved (`services::reserved_path`).
pub const PREFIX: &str = "/_theme";

/// Whether `path` is `/_theme` or under it: the route's paths, and never a
/// sibling such as `/_themes`, which is an ordinary path.
pub fn is_sheet_path(path: &str) -> bool {
    path.strip_prefix(PREFIX)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The per blog stylesheet router.
pub fn router() -> Router<AppState> {
    Router::new().route("/_theme/{name}", get(serve_sheet))
}

async fn serve_sheet(State(state): State<AppState>, Path(name): Path<String>) -> Response<Body> {
    let Some(requested) = hash_of_file_name(&name) else {
        return not_found();
    };
    let tenant = crate::theme::current_render_scope()
        .map(|scope| scope.tenant)
        .unwrap_or(DEFAULT_TENANT_ID);
    let answer = state.theme().serve_sheet(tenant, requested);
    if let Some(recompiled) = answer.store {
        // Off the request: the bytes are already right; this only brings
        // the stored row up to date with them.
        tokio::spawn(store(state.clone(), recompiled));
    }
    let mut response = Response::new(Body::from(answer.body));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/css; charset=utf-8"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(answer.cache_control),
    );
    response
        .extensions_mut()
        .insert(CacheControlIfSetsCookie(PRIVATE));
    response
}

/// Bring the blog's stored row up to date with the hash just served, with
/// the compare and swap. The pages already link that hash, so nothing is
/// rebuilt; a failure is retried by a later request.
async fn store(state: AppState, recompiled: Recompiled) {
    if let Err(e) = crate::theme::choice::store_recompiled(
        state.db(),
        recompiled.tenant,
        &recompiled.theme,
        &recompiled.sha256,
        recompiled.settings_rev,
        COMPILER,
    )
    .await
    {
        state
            .theme()
            .repair_failed(recompiled.tenant, &recompiled.sha256);
        tracing::warn!(
            tenant = %recompiled.tenant,
            theme = %recompiled.theme,
            error = %e,
            "failed to store a theme stylesheet hash"
        );
    }
}

fn not_found() -> Response<Body> {
    let mut response = Response::new(Body::from("Not found"));
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sheet_path_is_the_prefix_and_below_it_never_a_sibling() {
        assert!(is_sheet_path("/_theme"));
        assert!(is_sheet_path("/_theme/"));
        assert!(is_sheet_path(&format!("/_theme/{}.css", "a".repeat(64))));
        assert!(!is_sheet_path("/_themes"));
        assert!(!is_sheet_path("/_theme-archive/x"));
        assert!(!is_sheet_path("/x/_theme"));
    }
}
