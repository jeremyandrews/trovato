//! Multi-device session management (FR-7b, design §3, Story 4.4).
//!
//! Enumerate, rename, and revoke the sessions of an account — for the user
//! themselves, and for an admin over any account. Everything reads and writes
//! the Redis per-user index in [`crate::services::session_registry`]; nothing
//! here touches the tower-sessions cookie, expiry, or CSRF semantics.
//!
//! Revocation addresses a **device id**, not a session id, so the action a user
//! takes ("log this laptop out") stays meaningful across a `cycle_id` that
//! changed the underlying session id.

use super::flash;
use crate::routes::routing::{get, post};
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Json, Response};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;
use tracing::{info, warn};
use uuid::Uuid;

use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::routes::helpers::{
    render_not_found, render_server_error, require_csrf_header, require_login, require_login_json,
    require_permission, require_permission_json,
};
use crate::services::session_registry::{SESSION_DEVICE_ID, SessionEntry};
use crate::state::AppState;

/// Maximum length of a user-assigned device label.
const MAX_DEVICE_NAME_LEN: usize = 64;

/// One session as the management page renders it.
#[derive(Serialize)]
struct SessionView {
    device_id: String,
    device_name: String,
    user_agent: String,
    ip: String,
    created_at: String,
    last_seen: String,
    /// The same two times as timestamps, for the admin page, which writes
    /// them in the viewer's timezone (`admin_time`). The account's own page
    /// keeps the UTC text above.
    created_ts: i64,
    last_seen_ts: i64,
    /// Whether this is the session making the request. The UI marks it so a
    /// user does not log themselves out by mistake.
    is_current: bool,
}

/// Format a unix timestamp for display.
fn format_ts(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn to_view(entry: &SessionEntry, current_device: Option<Uuid>) -> SessionView {
    SessionView {
        device_id: entry.device_id.to_string(),
        device_name: entry.device_name.clone(),
        user_agent: entry.user_agent.clone(),
        ip: entry.ip.clone(),
        created_at: format_ts(entry.created_at),
        last_seen: format_ts(entry.last_seen),
        created_ts: entry.created_at,
        last_seen_ts: entry.last_seen,
        is_current: current_device == Some(entry.device_id),
    }
}

// ─── User self-service ───────────────────────────────────────────────────────

/// `GET /user/sessions` — the caller's active sessions (AC-2).
async fn sessions_page(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let current_device = session.get::<Uuid>(SESSION_DEVICE_ID).await.ok().flatten();
    let entries = state
        .session_registry()
        .list(user.id)
        .await
        .unwrap_or_default();
    let views: Vec<SessionView> = entries.iter().map(|e| to_view(e, current_device)).collect();

    let csrf_token = crate::form::csrf::generate_csrf_token(&session).await;

    let mut context = tera::Context::new();
    context.insert("csrf_token", &csrf_token);
    context.insert("user", &user);
    context.insert("sessions", &views);
    context.insert("is_admin_view", &false);
    crate::routes::helpers::inject_site_context(&state, &session, &mut context, "/user/sessions")
        .await;

    match state.theme().tera().render("user/sessions.html", &context) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the sessions page");
            render_server_error("Could not render the sessions page.")
        }
    }
}

/// Body of the session rename endpoint.
#[derive(Deserialize)]
pub struct RenameSessionRequest {
    /// The new label.
    #[serde(default)]
    pub device_name: Option<String>,
}

/// `POST /user/sessions/{device_id}/rename` — relabel a device (AC-1).
async fn rename_session(
    State(state): State<AppState>,
    session: Session,
    Path(device_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<RenameSessionRequest>,
) -> Response {
    let user = match require_login_json(&state, &session).await {
        Ok(u) => u,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }

    let name = body.device_name.unwrap_or_default();
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_DEVICE_NAME_LEN {
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "Give the device a name of 1 to 64 characters.",
        )
        .into_response();
    }

    match state
        .session_registry()
        .rename(user.id, device_id, name)
        .await
    {
        Ok(true) => Json(serde_json::json!({ "success": true })).into_response(),
        Ok(false) => crate::error::AppError::with_status(StatusCode::NOT_FOUND, "No such session.")
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to rename a session");
            crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not rename the session.",
            )
            .into_response()
        }
    }
}

/// `POST /user/sessions/{device_id}/revoke` — remote logout (AC-2).
async fn revoke_session(
    State(state): State<AppState>,
    session: Session,
    Path(device_id): Path<Uuid>,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    headers: HeaderMap,
) -> Response {
    let user = match require_login_json(&state, &session).await {
        Ok(u) => u,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }
    // The trusted-proxy-gated client address, not raw `X-Forwarded-For`,
    // which a client writes for itself.
    let ip = client_ip.0;

    // Scoped to the caller's own user id, so a device id belonging to another
    // account is simply not found.
    match state.session_registry().revoke(user.id, device_id).await {
        Ok(Some(entry)) => {
            info!(user_id = %user.id, device = %device_id, "session revoked by user");
            state
                .security_audit()
                .emit(
                    SecurityEvent::new(SecurityEventKind::SessionRevokedByUser)
                        .user(user.id)
                        .subject(&entry.session_id)
                        .ip(ip)
                        .user_agent(entry.user_agent.clone())
                        .detail("device_id", device_id.to_string())
                        .detail("device_name", entry.device_name),
                )
                .await;
            Json(serde_json::json!({ "success": true })).into_response()
        }
        Ok(None) => crate::error::AppError::with_status(StatusCode::NOT_FOUND, "No such session.")
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to revoke a session");
            crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not revoke the session.",
            )
            .into_response()
        }
    }
}

/// `POST /user/sessions/revoke-others` — log out everywhere else (AC-2).
///
/// Deliberately keeps the caller's own session: the point is to evict everything
/// *else*, and logging the user out of the page they clicked from would make the
/// action self-defeating.
async fn revoke_other_sessions(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    headers: HeaderMap,
) -> Response {
    let user = match require_login_json(&state, &session).await {
        Ok(u) => u,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }
    // The trusted-proxy-gated client address, not raw `X-Forwarded-For`,
    // which a client writes for itself.
    let ip = client_ip.0;
    let current_device = session.get::<Uuid>(SESSION_DEVICE_ID).await.ok().flatten();

    match state
        .session_registry()
        .revoke_all_except(user.id, current_device)
        .await
    {
        Ok(revoked) => {
            info!(user_id = %user.id, count = revoked.len(), "other sessions revoked by user");
            for entry in &revoked {
                state
                    .security_audit()
                    .emit(
                        SecurityEvent::new(SecurityEventKind::SessionRevokedByUser)
                            .user(user.id)
                            .subject(&entry.session_id)
                            .ip(ip.clone())
                            .user_agent(entry.user_agent.clone())
                            .detail("device_id", entry.device_id.to_string())
                            .detail("device_name", entry.device_name.clone())
                            .detail("bulk", true),
                    )
                    .await;
            }
            Json(serde_json::json!({ "success": true, "revoked": revoked.len() })).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to revoke other sessions");
            crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not revoke the other sessions.",
            )
            .into_response()
        }
    }
}

// ─── Admin oversight (AC-3) ──────────────────────────────────────────────────

/// The admin sessions page's one form. Each row's Sign out button joins it
/// through its `form` attribute and names its own revoke address in
/// `formaction`, so a list of any length builds one form.
const ADMIN_SESSIONS_FORM_ID: &str = "admin_sessions_form";

/// `GET /admin/users/{user_id}/sessions` — any account's active sessions.
async fn admin_sessions_page(
    State(state): State<AppState>,
    session: Session,
    Path(user_id): Path<Uuid>,
) -> Response {
    let admin = match require_permission(&state, &session, "administer users").await {
        Ok(admin) => admin,
        Err(resp) => return resp,
    };

    let Ok(Some(subject)) = state.users().find_by_id(user_id).await else {
        return render_not_found();
    };

    let entries = state
        .session_registry()
        .list(user_id)
        .await
        .unwrap_or_default();
    // An admin viewing someone else's list has no "current" session in it.
    let listed: Vec<SessionView> = entries.iter().map(|e| to_view(e, None)).collect();

    let path = format!("/admin/users/{user_id}/sessions");
    let mut context = tera::Context::new();
    if !listed.is_empty() {
        let form = crate::form::Form::new(ADMIN_SESSIONS_FORM_ID).action(path.clone());
        match crate::routes::admin_form::render(&state, &session, &admin, form, &[]).await {
            Ok(html) => context.insert("form", &html),
            Err(response) => return response,
        }
    }
    context.insert("form_id", ADMIN_SESSIONS_FORM_ID);
    // For the admin layout's `csrf-token` meta tag, which a script revoking
    // through the JSON answer sends back in `X-CSRF-Token`; the form carries
    // its own.
    context.insert(
        "csrf_token",
        &crate::form::csrf::generate_csrf_token(&session).await,
    );
    context.insert("user", &subject);
    context.insert("sessions", &listed);
    context.insert("is_admin_view", &true);
    context.insert("path", &path);

    // In the admin shell, like every other admin page; it used to render the
    // account owner's own front end page.
    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    crate::routes::helpers::render_admin_template(&state, &viewer, "admin/sessions.html", context)
        .await
}

/// `POST /admin/users/{user_id}/sessions/{device_id}/revoke` — admin remote
/// logout of any account's session.
async fn admin_revoke_session(
    State(state): State<AppState>,
    session: Session,
    Path((user_id, device_id)): Path<(Uuid, Uuid)>,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    // The admin page posts its pipeline form, so signing a device out works
    // with JavaScript off; a script (and the tests) send the CSRF header and
    // get JSON back, as before.
    let posted = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|ct| ct.starts_with("application/x-www-form-urlencoded"))
        .map(|_| {
            crate::content::submission::PostedForm(
                url::form_urlencoded::parse(&body).into_owned().collect(),
            )
        });
    let back = format!("/admin/users/{user_id}/sessions");
    let mut form_state = None;
    let admin = if let Some(posted) = &posted {
        let admin = match require_permission(&state, &session, "administer users").await {
            Ok(u) => u,
            Err(refusal) => return refusal,
        };
        match crate::routes::admin_form::check(
            &state,
            &session,
            &admin,
            posted,
            ADMIN_SESSIONS_FORM_ID,
            Vec::new(),
        )
        .await
        {
            Ok(checked) => form_state = Some(checked),
            Err(Ok(errors)) => return super::admin_form::refused(&errors),
            Err(Err(refusal)) => return refusal,
        }
        admin
    } else {
        let admin = match require_permission_json(&state, &session, "administer users").await {
            Ok(u) => u,
            Err(refusal) => return refusal.into_response(),
        };
        if let Err(refusal) = require_csrf_header(&session, &headers).await {
            return refusal.into_response();
        }
        admin
    };
    // The trusted-proxy-gated client address, not raw `X-Forwarded-For`,
    // which a client writes for itself.
    let ip = client_ip.0;

    match state.session_registry().revoke(user_id, device_id).await {
        Ok(Some(entry)) => {
            warn!(
                admin_id = %admin.id,
                user_id = %user_id,
                device = %device_id,
                "session revoked by admin"
            );
            state
                .security_audit()
                .emit(
                    SecurityEvent::new(SecurityEventKind::SessionRevokedByAdmin)
                        // The subject is the account acted upon; the actor is the
                        // admin. Both are recorded, because "who did this to my
                        // account?" is the question this event answers.
                        .user(user_id)
                        .actor(admin.id)
                        .subject(&entry.session_id)
                        .ip(ip)
                        .user_agent(entry.user_agent.clone())
                        .detail("device_id", device_id.to_string())
                        .detail("device_name", entry.device_name),
                )
                .await;
            if let (Some(posted), Some(form_state)) = (&posted, &form_state) {
                crate::routes::admin_form::submitted(&state, &admin, form_state, posted).await;
                flash::set(&session, flash::Level::Status, "The device was signed out.").await;
                return axum::response::Redirect::to(&back).into_response();
            }
            Json(serde_json::json!({ "success": true })).into_response()
        }
        Ok(None) if posted.is_some() => render_not_found(),
        Ok(None) => crate::error::AppError::with_status(StatusCode::NOT_FOUND, "No such session.")
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to revoke a session as admin");
            crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not revoke the session.",
            )
            .into_response()
        }
    }
}

/// The routes this module serves under `/user` (`super::account`).
pub(crate) const ACCOUNT_ROUTES: &[super::account::AccountRoute] = &[
    super::account::AccountRoute {
        path: "/user/sessions",
        param: super::account::Param::Any,
        methods: || get(sessions_page),
    },
    super::account::AccountRoute {
        path: "/user/sessions/{device_id}/rename",
        param: super::account::Param::Any,
        methods: || post(rename_session),
    },
    super::account::AccountRoute {
        path: "/user/sessions/{device_id}/revoke",
        param: super::account::Param::Any,
        methods: || post(revoke_session),
    },
    super::account::AccountRoute {
        path: "/user/sessions/revoke-others",
        param: super::account::Param::Any,
        methods: || post(revoke_other_sessions),
    },
];

/// The session-management router.
pub fn router() -> Router<AppState> {
    super::account::serve(Router::new(), ACCOUNT_ROUTES)
        .route("/admin/users/{user_id}/sessions", get(admin_sessions_page))
        .route(
            "/admin/users/{user_id}/sessions/{device_id}/revoke",
            post(admin_revoke_session),
        )
}
