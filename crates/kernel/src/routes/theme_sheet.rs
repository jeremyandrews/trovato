//! `GET /_theme/{sha256}.css`: a site's compiled theme settings (themes part
//! (c), `docs/design/themes.md`, "Compilation (part (c))").
//!
//! The site is the one the request's host resolved to (its render scope),
//! never one named by the URL: the hash only says which bytes the page
//! expected. The site's current hash is served `public, max-age=31536000,
//! immutable`; any other well formed name gets the site's current sheet as
//! `private, max-age=300`, and a name that is not 64 lowercase hex
//! characters and `.css` is 404. The handler never touches the session; if a
//! layer outside it adds `Set-Cookie` anyway, the edge cache layer sends
//! `private, max-age=300` instead (`middleware::edge_cache`,
//! [`CacheControlIfSetsCookie`]).
//!
//! `GET /_theme/preview` and `GET /_theme/preview.css` (themes part (l)): the
//! site's front page drawn with its owner's unsaved theme settings, and those
//! settings compiled, for the owner alone and never stored by any cache. The
//! preview page is the one response its own origin may frame
//! (`FramePolicy`).

use crate::routes::routing::get;
use axum::{
    Extension, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderValue, Response, StatusCode, header},
    response::IntoResponse,
};
use tower_sessions::Session;
use uuid::Uuid;

use crate::middleware::edge_cache::CacheControlIfSetsCookie;
use crate::middleware::language::ResolvedLanguage;
use crate::middleware::security_headers::FramePolicy;
use crate::models::tenant::{DEFAULT_TENANT_ID, TenantContext};
use crate::state::AppState;
use crate::theme::choice::SiteTheme;
use crate::theme::compile::{COMPILER, compile, hash_of_file_name};
use crate::theme::sheet::{PRIVATE, Recompiled};

/// The route's path prefix, reserved (`services::reserved_path`).
pub const PREFIX: &str = "/_theme";

/// Whether `path` is `/_theme` or under it: the route's paths, and never a
/// sibling such as `/_themes`, which is an ordinary path.
pub fn is_sheet_path(path: &str) -> bool {
    path.strip_prefix(PREFIX)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The preview page.
const PREVIEW_PAGE: &str = "/_theme/preview";

/// The stylesheet the preview page links.
pub const PREVIEW_SHEET: &str = "/_theme/preview.css";

/// Whether `path` is a hashed sheet's: under the prefix and not a preview
/// route. Those never read the session, so the layers that act on a signed
/// in session (the session index, required actions) pass them by; the
/// preview routes are an owner's pages and go through them.
pub fn is_public_sheet_path(path: &str) -> bool {
    path.starts_with("/_theme/") && path != PREVIEW_PAGE && path != PREVIEW_SHEET
}

/// Every preview response: no cache, shared or the browser's, keeps it.
const NO_STORE: &str = "no-store, private";

/// The per site stylesheet router, and the preview routes, matched before
/// the hashed name.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/_theme/preview", get(preview_page))
        .route("/_theme/preview.css", get(preview_sheet))
        .route("/_theme/{name}", get(serve_sheet))
}

/// The site the request's host resolved to (its render scope), the one
/// `base.html` links a sheet for.
fn host_site() -> Uuid {
    crate::theme::current_render_scope()
        .map(|scope| scope.tenant)
        .unwrap_or(DEFAULT_TENANT_ID)
}

async fn serve_sheet(State(state): State<AppState>, Path(name): Path<String>) -> Response<Body> {
    let Some(requested) = hash_of_file_name(&name) else {
        return not_found();
    };
    let tenant = host_site();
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

/// Bring the site's stored row up to date with the hash just served, with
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

/// The host site's theme as its owner is previewing it, or a 403 for anyone
/// else, an owner of another site included.
async fn owner_preview(
    state: &AppState,
    session: &Session,
    tenant: Option<Extension<TenantContext>>,
) -> Result<SiteTheme, Response<Body>> {
    let site = host_site();
    // In `header` mode the asker's site comes from a header, the host's from
    // the host: a preview is only ever of the site the host serves.
    match super::admin_customise::require_themer(state, session, tenant).await {
        Ok(who) if who.tenant == site => {
            Ok(super::admin_customise::previewed_theme(state, session, site).await)
        }
        _ => Err(super::helpers::render_forbidden(
            "Only this site's owner may preview its theme.",
        )),
    }
}

/// The preview page's query: a `path` to preview is not offered yet.
#[derive(serde::Deserialize)]
struct PageQuery {
    path: Option<String>,
}

/// `GET /_theme/preview`: the front page in the previewed theme, linking
/// [`PREVIEW_SHEET`], framable by its own origin.
async fn preview_page(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
    Extension(lang): Extension<ResolvedLanguage>,
    Query(query): Query<PageQuery>,
) -> Response<Body> {
    // Configured as the front page, it would answer for `/`, which must
    // never be framed; the 404 has `/` fall back to the stock front page.
    if query.path.is_some() || super::front::is_front_page_request() {
        return not_found();
    }
    let site = match owner_preview(&state, &session, tenant).await {
        Ok(site) => site,
        Err(refusal) => return refusal,
    };
    let page = super::front::render_front_page(&state, &session, lang.0, None);
    let mut response = crate::theme::in_preview(host_site(), site, page).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
    response.extensions_mut().insert(FramePolicy::same_origin());
    response
}

/// `GET /_theme/preview.css`: the previewed settings, compiled on each
/// request and kept nowhere.
async fn preview_sheet(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
) -> Response<Body> {
    match owner_preview(&state, &session, tenant).await {
        Ok(site) => (
            [
                (header::CONTENT_TYPE, "text/css; charset=utf-8"),
                (header::CACHE_CONTROL, NO_STORE),
            ],
            compile(&site.settings, site.palette.as_deref(), site.code),
        )
            .into_response(),
        Err(refusal) => refusal,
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

    #[test]
    fn the_preview_routes_are_not_public_sheets() {
        assert!(is_public_sheet_path(&format!(
            "/_theme/{}.css",
            "a".repeat(64)
        )));
        assert!(!is_public_sheet_path(PREVIEW_PAGE));
        assert!(!is_public_sheet_path(PREVIEW_SHEET));
        assert!(!is_public_sheet_path("/_themes/x"));
    }
}
