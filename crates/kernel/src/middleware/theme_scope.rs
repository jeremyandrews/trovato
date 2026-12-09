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
    let tenant = request_blog();
    // HTTP/2 carries the host as the request authority, with no `Host` header.
    let host = request
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .or_else(|| request.uri().authority().map(|a| a.to_string()));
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
                crate::site_problems::scope_request(host.as_deref(), next.run(request)),
            )),
        ),
    )
    .await
}

/// The blog whose theme a request renders with: the blog its content is
/// scoped to (`tenant_scope`, set by `resolve_tenant` in `host` mode only), or
/// the default tenant. Never the `TenantContext`, which `header` mode fills
/// from a request header: the edge cache varies on the cookie alone, so a
/// theme chosen by a header would be cached and served to every visitor of
/// that path.
fn request_blog() -> uuid::Uuid {
    crate::tenant_scope::tenant().unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::get;
    use tower::ServiceExt;
    use uuid::Uuid;

    use crate::models::tenant::{DEFAULT_TENANT_ID, TenantContext};

    /// A router that answers with the blog the theme scope chose, behind an
    /// outer layer that marks every request as `blog`'s the way `header`
    /// mode does.
    fn app(blog: Uuid) -> Router {
        Router::new()
            .route(
                "/",
                get(|| async {
                    crate::theme::current_render_scope()
                        .map(|scope| scope.tenant.to_string())
                        .unwrap_or_default()
                }),
            )
            .layer(axum::middleware::from_fn(super::scope_theme))
            .layer(axum::middleware::from_fn(
                move |mut request: axum::extract::Request, next: axum::middleware::Next| async move {
                    request.extensions_mut().insert(TenantContext {
                        id: blog,
                        name: "Blog".into(),
                        machine_name: "blog".into(),
                    });
                    next.run(request).await
                },
            ))
    }

    async fn themed_for(app: Router) -> String {
        let response = app
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn the_theme_follows_the_content_scope_not_the_tenant_header() {
        let blog = Uuid::now_v7();
        // Outside a `host` mode scope (`header` mode, say) the request
        // renders the default tenant's theme whatever its header named.
        assert_eq!(themed_for(app(blog)).await, DEFAULT_TENANT_ID.to_string());
        // Inside one it renders the scoped blog's.
        let scoped = crate::tenant_scope::scope(
            crate::tenant_scope::Scope {
                tenant: blog,
                network_host: false,
            },
            themed_for(app(DEFAULT_TENANT_ID)),
        )
        .await;
        assert_eq!(scoped, blog.to_string());
    }
}
