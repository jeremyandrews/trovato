//! Background exports of a stored gather.
//!
//! `POST /api/v1/gather/{query_id}/export` starts one for the signed in user
//! and `GET /api/v1/gather-export/{id}/download` serves the finished file, once,
//! to the user who asked and on the site they asked from. Progress is the
//! batch record, `GET /api/v1/batch/{batch_id}`. See
//! `docs/design/gather-batch-executor.md`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use crate::batch::{DownloadStart, ExportError};
use crate::error::AppError;
use crate::routes::gather::gather_denied_json;
use crate::routes::helpers::require_csrf_header;
use crate::routes::item::get_user_context;
use crate::state::AppState;

/// The answer to a started export.
#[derive(Serialize)]
struct Started {
    /// The export: what the download names.
    export_id: Uuid,
    /// The progress record: `GET /api/v1/batch/{batch_id}`.
    batch_id: Uuid,
    /// Where the file is downloaded once it is ready.
    download_url: String,
}

/// Start a background export of a stored gather.
///
/// POST /api/v1/gather/{query_id}/export
async fn start_export(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(query_id): Path<String>,
) -> Result<Response, AppError> {
    let user = get_user_context(&session, &state).await;
    if !user.authenticated {
        return Err(AppError::unauthorized("authentication required"));
    }
    require_csrf_header(&session, &headers).await.map_err(|_| {
        AppError::forbidden("Invalid or missing CSRF token. Include X-CSRF-Token header.")
    })?;

    match state.gather_export().request(&user, &query_id).await {
        Ok(started) => {
            // Nobody waits for cron: start a drain now (cron and the resident
            // runner drain the queue too).
            let cron = state.cron().clone();
            tokio::spawn(async move {
                if let Err(e) = cron.drain_gather_export_jobs().await {
                    tracing::warn!(error = %e, "gather export drain failed");
                }
            });
            Ok((
                StatusCode::ACCEPTED,
                Json(Started {
                    export_id: started.export_id,
                    batch_id: started.batch_id,
                    download_url: format!("/api/v1/gather-export/{}/download", started.export_id),
                }),
            )
                .into_response())
        }
        Err(ExportError::NotFound) => Err(AppError::not_found_id("query", &query_id)),
        Err(ExportError::Denied(denied)) => Ok(gather_denied_json(&denied)),
        Err(ExportError::Unsupported(reason)) => Err(AppError::Status {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: reason,
        }),
        Err(ExportError::Conflict) => Err(AppError::conflict(
            "You already have an export running on this site.",
        )),
        Err(ExportError::Internal(e)) => Err(AppError::internal_ctx(e, "start gather export")),
    }
}

/// Download a finished export, once.
///
/// GET /api/v1/gather-export/{id}/download
async fn download(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let user = get_user_context(&session, &state).await;
    if !user.authenticated {
        return Err(AppError::unauthorized("authentication required"));
    }
    let executor = state.gather_export();
    let start = executor
        .begin_download(id, user.id, crate::tenant_scope::tenant())
        .await
        .map_err(|e| AppError::internal_ctx(e, "start gather export download"))?;
    match start {
        // Not the requester's, or not on this site: as if it did not exist,
        // for an administrator too.
        DownloadStart::NotFound => Err(AppError::not_found_id("export", id)),
        DownloadStart::Gone(message) => Err(AppError::Status {
            status: StatusCode::GONE,
            message,
        }),
        DownloadStart::NotReady(message) => Err(AppError::conflict(message)),
        DownloadStart::Ready(download) => {
            let (extension, content_type) = executor.format();
            let body = axum::body::Body::from_stream(executor.stream(id, download));
            Ok((
                [
                    (header::CACHE_CONTROL, "no-store, private".to_string()),
                    (header::CONTENT_TYPE, content_type.to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"gather-export-{id}.{extension}\""),
                    ),
                ],
                body,
            )
                .into_response())
        }
    }
}

/// The gather export routes.
pub fn api() -> super::api::ApiRoutes {
    use super::api::doc;
    super::api::ApiRoutes::new("gather-export")
        .post(
            "/gather/{query_id}/export",
            start_export,
            doc("Run a stored item gather in the background into a file (signed in)").describe(
                "Answers 202 with `export_id`, `batch_id` and `download_url`; 409 when \
                     you already have an export running, 422 when the gather cannot be \
                     exported (not over `item`, grouped, joined or network wide). Progress \
                     is `GET /api/v1/batch/{batch_id}`.",
            ),
        )
        .get(
            "/gather-export/{id}/download",
            download,
            doc("Download a finished gather export, once (the user who asked)").describe(
                "JSON Lines, one row per line, ordered by item id. 404 for anyone but \
                     the requester, 409 while it runs, 410 once downloaded or expired.",
            ),
        )
}
