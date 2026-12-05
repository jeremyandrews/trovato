//! "Download my data": one JSON document holding everything the site keeps that
//! is the account holder's own.
//!
//! # Why this exists at all
//!
//! For a site operated from the EU with open registration, GDPR article 15 gives a
//! person the right to a copy of their data, and until now Trovato had no way to
//! produce one. That is the legal reading; the practical one is that a person who
//! cannot get their own writing back out of a site does not really have it.
//!
//! # What is in it, and what is deliberately not
//!
//! In: the profile fields, the roles held, every authored item with its fields and
//! timestamps, every comment, and the metadata of active sessions.
//!
//! Not in: **anything the person merely looked at.** Trovato keeps no reading
//! history to export, and the page says so rather than leaving the absence to be
//! guessed at. Also not in: session tokens or credential material. A session's
//! metadata answers "which of my devices are logged in"; the token would let
//! whoever holds the file *be* those devices, which is the opposite of a privacy
//! feature.
//!
//! A split ZIP gives the member a durable copy they can extract offline.
//! A list of expiring links requires a live site until every file is fetched.
//! Presigned storage URLs would also let a forwarded link bypass the owner check.

use crate::content::submission::PostedForm;
use axum::extract::Path;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, Redirect};
use axum::response::{IntoResponse, Response};
use tower_sessions::Session;
use uuid::Uuid;

use crate::state::AppState;

use super::helpers::require_login;

/// The rate-limit category for the export.
const RATE_CATEGORY: &str = "data_export";

/// Serve the export.
///
/// GET /user/data-export.json
pub async fn export_my_data(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    match content_counts(&state, user.id).await {
        Ok((items, files)) if items >= 1000 || files > 0 => {
            return Redirect::to(PAGE).into_response();
        }
        Err(_) => return super::helpers::render_server_error("Failed to check export size."),
        Ok(_) => {}
    }
    if let Some(response) = limited(&state, user.id).await {
        return response;
    }

    let pool = state.db();
    let mut body = Vec::new();
    if let Err(e) = crate::services::data_export::write_document(
        pool,
        state.session_registry(),
        &user,
        &mut body,
    )
    .await
    {
        tracing::error!(error = %e, "failed to build export");
        return super::helpers::render_server_error("Failed to build the export.");
    }

    // A filename an operating system will keep, derived from the username rather
    // than trusting it: a username is user input and this ends up in a header.
    let safe_name: String = user
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    let filename = format!("trovato-data-{safe_name}.json");

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")).unwrap_or_else(
            |_| HeaderValue::from_static("attachment; filename=\"trovato-data.json\""),
        ),
    );
    // Never cached: it is a personal document served over an authenticated session.
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, private"),
    );

    tracing::info!(user_id = %user.id, "data export served");

    (StatusCode::OK, headers, body).into_response()
}

const PAGE: &str = "/user/data-export";

async fn content_counts(state: &AppState, id: Uuid) -> sqlx::Result<(i64, i64)> {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM item WHERE author_id=$1 AND ($2::uuid IS NULL OR tenant_id=$2)),
                (SELECT count(*) FROM file_managed WHERE owner_id=$1 AND ($2::uuid IS NULL OR tenant_id=$2))",
    )
    .bind(id)
    .bind(crate::tenant_scope::tenant())
    .fetch_one(state.db())
    .await
}

async fn limited(state: &AppState, id: Uuid) -> Option<Response> {
    let seconds = state
        .rate_limiter()
        .check(RATE_CATEGORY, &id.to_string())
        .await
        .err()?;
    Some(
        (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, seconds.to_string())],
            "One export request per hour.",
        )
            .into_response(),
    )
}

pub(super) async fn request(
    State(state): State<AppState>,
    session: Session,
    axum::Form(pairs): axum::Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let posted = PostedForm(pairs);
    let form =
        match super::admin_form::check(&state, &session, &user, &posted, "data_export", Vec::new())
            .await
        {
            Ok(form) => form,
            Err(Err(response)) => return response,
            Err(Ok(errors)) => return super::admin_form::refused(&errors),
        };
    if let Some(response) = limited(&state, user.id).await {
        return response;
    }
    if let Err(e) = sqlx::query(
        "INSERT INTO data_export_job(id,user_id,tenant_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(user.id)
    .bind(crate::tenant_scope::tenant())
    .execute(state.db())
    .await
    {
        tracing::error!(error=%e,"could not queue export");
        return super::helpers::render_server_error("Failed to request archive.");
    }
    super::admin_form::submitted(&state, &user, &form, &posted).await;
    Redirect::to(PAGE).into_response()
}

pub(super) async fn page(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let job = sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT jsonb_build_object(
            'id', id,
            'status', CASE WHEN expires_at <= now() AND status='ready' THEN 'expired' ELSE status END,
            'expires', to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI UTC'),
            'count', jsonb_array_length(parts),
            'missing', missing)
         FROM data_export_job
         WHERE user_id = $1 AND tenant_id IS NOT DISTINCT FROM $2
         ORDER BY requested_at DESC LIMIT 1",
    )
    .bind(user.id)
    .bind(crate::tenant_scope::tenant())
    .fetch_optional(state.db())
    .await;
    let Ok(job) = job else {
        return super::helpers::render_server_error("Failed to read archive status.");
    };
    let mut context = tera::Context::new();
    let Ok((items, files)) = content_counts(&state, user.id).await else {
        return super::helpers::render_server_error("Failed to read account content counts.");
    };
    context.insert("items", &items);
    context.insert("files", &files);
    if let Some(job) = job {
        context.insert("job", &job);
    }
    let form = crate::form::Form::new("data_export")
        .action(PAGE)
        .element("op", crate::form::FormElement::submit("Request archive"));
    match super::admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => context.insert("request_form", &html),
        Err(response) => return response,
    }
    context.insert("max_bytes", &state.runtime().data_export_part_max_bytes);
    context.insert("hours", &state.runtime().data_export_retention_hours);
    super::helpers::inject_site_context(&state, &session, &mut context, PAGE).await;
    match state
        .theme()
        .tera()
        .render("user/data_export.html", &context)
    {
        Ok(html) => ([(header::CACHE_CONTROL, "no-store, private")], Html(html)).into_response(),
        Err(e) => {
            tracing::error!(error=?e,"rendering export page");
            super::helpers::render_server_error("Failed to display archive.")
        }
    }
}

pub(super) async fn part(
    State(state): State<AppState>,
    session: Session,
    Path((id, n)): Path<(Uuid, i32)>,
) -> Response {
    let Ok(user) = require_login(&state, &session).await else {
        return Redirect::to("/user/login").into_response();
    };
    if n < 1 {
        return StatusCode::NOT_FOUND.into_response();
    }
    let uri = sqlx::query_scalar::<_, Option<String>>(
        "SELECT parts -> $3::integer ->> 'uri' FROM data_export_job WHERE id=$1 AND user_id=$2 AND
             status='ready' AND expires_at>now() AND tenant_id IS NOT DISTINCT FROM $4",
    )
    .bind(id)
    .bind(user.id)
    .bind(n - 1)
    .bind(crate::tenant_scope::tenant())
    .fetch_optional(state.db())
    .await;
    let uri = match uri {
        Ok(Some(Some(uri))) => uri,
        Ok(_) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return super::helpers::render_server_error("Failed to read archive status."),
    };
    match state.files().storage().read_stream(&uri, None).await {
        Ok(part) => (
            [
                (header::CACHE_CONTROL, "no-store, private".to_string()),
                (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"export-{id}.zip.{n:03}\""),
                ),
            ],
            axum::body::Body::from_stream(part.stream),
        )
            .into_response(),
        Err(_) => super::helpers::render_server_error("Failed to read archive part."),
    }
}
