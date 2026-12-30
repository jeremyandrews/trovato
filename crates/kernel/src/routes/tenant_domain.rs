//! The reverse-proxy certificate-authorization endpoint for custom domains
//! (BG4 part a): `GET /_tenant/domain-allowed?domain=`.
//!
//! A Caddy-style `on_demand_tls` reverse proxy asks this before issuing a
//! certificate for a hostname it has not seen. Answered purely from the
//! in-memory tenant directory (no query), reachable only by an operator
//! (loopback, or `DOMAIN_CHECK_SECRET` as a bearer token, the same gate
//! `/metrics` uses, `crate::routes::health::is_operator`), so a signup
//! cannot cause on-demand issuance: see `docs/design/hosted-tenancy.md`
//! "TLS". A subdomain of the base domain is refused too, even if it has a
//! `tenant_domain` row, it is already covered by the wildcard certificate,
//! so on-demand issuance for it is never needed and never granted.

use crate::routes::routing::get;
use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::models::tenant::normalize_host;
use crate::state::AppState;

/// Create the router for this one route.
pub fn router() -> Router<AppState> {
    Router::new().route("/_tenant/domain-allowed", get(domain_allowed))
}

#[derive(serde::Deserialize)]
struct DomainQuery {
    domain: String,
}

async fn domain_allowed(
    State(state): State<AppState>,
    query: Result<Query<DomainQuery>, QueryRejection>,
    request: Request,
) -> Response {
    // The operator gate first, before the query is even looked at, so a
    // stranger cannot tell this route from any other missing page by
    // leaving `?domain=` off and getting a `400`.
    if !crate::routes::health::is_operator(&request, state.runtime().domain_check_secret.as_deref())
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(Query(query)) = query else {
        return StatusCode::BAD_REQUEST.into_response();
    };

    let Some(hostname) = normalize_host(&query.domain) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    if let Some(base) = &state.runtime().base_domain
        && (hostname == *base || hostname.ends_with(&format!(".{base}")))
    {
        // Already covered by the wildcard certificate: never grant on-demand
        // issuance for it, whether or not it also has a tenant_domain row.
        return StatusCode::NOT_FOUND.into_response();
    }

    if state.tenant_domains().contains(&hostname) {
        StatusCode::OK.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}
