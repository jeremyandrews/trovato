//! Choose the theme a request renders with (B108).
//!
//! The theme engine renders `/admin` pages with the admin theme and every
//! other page with the request's blog's theme (`theme::choice`). Which one a render
//! is for is set here, once per request, from the request path, so every
//! template a handler or an outer layer renders (the page, its forms, an
//! error page) comes from the same theme.
//!
//! The request's session is scoped here too (B85b), so a render that is not
//! handed the session (`render_admin_template`) can still take the status
//! messages waiting for it (`routes::flash`), and so is a place for its
//! active language, which language negotiation fills in and every render's
//! `t` reads (`crate::i18n::scope_request`).

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;

/// Run the rest of the request inside its theme scope, with its session where
/// the status messages are taken from (`routes::flash`) and its language
/// (`crate::i18n`), answering a request
/// that spent a header CSRF token with the next one (`form::csrf`).
pub async fn scope_theme(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    // The blog `resolve_tenant` (an outer layer) resolved this request to:
    // the default tenant on a single site install, the header's in `header`
    // mode, the host's in `host` mode.
    let tenant = request
        .extensions()
        .get::<crate::models::tenant::TenantContext>()
        .map(|t| t.id)
        .unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID);
    let session = request
        .extensions()
        .get::<tower_sessions::Session>()
        .cloned();
    crate::form::csrf::scope_request(
        session.clone(),
        crate::routes::flash::scope_request(
            session,
            crate::i18n::scope_request(crate::theme::scope_request_for(
                &path,
                tenant,
                next.run(request),
            )),
        ),
    )
    .await
}
