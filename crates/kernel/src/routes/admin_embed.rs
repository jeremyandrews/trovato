//! Admin surface for the async auto-embed lifecycle (P11f / D-51, D-52).
//!
//! Item embeddings are generated asynchronously off the save path (D-52). These
//! admin-only JSON endpoints make that lifecycle observable and operable:
//!
//! - `GET  /admin/embed/status` — counts of items by embedding state
//!   (`pending` / `indexed` / `failed`, D-51's observable state);
//! - `POST /admin/embed/backfill` — enqueue embed jobs for items missing an
//!   embedding for the active model, in a bounded batch. This is also the
//!   **model-change re-embed** trigger: after the embedding model changes,
//!   every item is "missing an embedding for the active model", so a backfill
//!   re-enqueues them (old-model vectors are harmlessly retained — the
//!   similarity read path filters by the active model).
//!
//! Mutations require a valid `X-CSRF-Token` header and admin authorization.
//!
//! The per type embedding policy (B341) is an HTML form, drawn on the search
//! settings screen (`/admin/config/search`) beside the other search settings
//! by [`embedding_form`], and saved by `POST /admin/config/search/embedding`
//! through the forms pipeline. It takes `administer site`, as the rest of that
//! screen does.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::Deserialize;
use serde_json::json;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::error::AppError;
use crate::form::{FormElement, ValidationError};
use crate::services::embed_index::{self, EmbedPolicy};
use crate::state::AppState;

use super::flash;
use super::helpers::{
    render_server_error, require_admin_json, require_csrf_header, require_permission,
};

/// The embedding form's id, and where it posts.
pub const EMBEDDING_FORM_ID: &str = "search_embedding_form";

/// The screen the embedding form is drawn on, and goes back to.
const SEARCH_SETTINGS: &str = "/admin/config/search";

/// One content type's row in the embedding form.
pub struct EmbedTypeRow {
    /// The type's machine name, the value `sync_types` holds.
    pub machine_name: String,
    /// What the type is called.
    pub label: String,
}

/// The embedding form: one box per content type, ticked when the type embeds
/// when it is saved rather than from the queue. `words` puts a description
/// with arguments into the viewer's admin language.
pub fn embedding_form(
    types: &[EmbedTypeRow],
    policy: &EmbedPolicy,
    words: impl Fn(&str, &[(&str, &str)]) -> String,
) -> crate::form::Form {
    let mut fieldset = FormElement::fieldset()
        .title("Embed when saved")
        .description(
            "By default an item's embedding, which similarity search and related content \
             use, is made from the queue after the item is saved, so saving never waits on \
             the AI provider. Tick a type to make its embedding while the item is saved \
             instead: the save takes longer, and the item is normally findable by similarity \
             at once; if that embed fails it is not retried until a backfill. This only \
             matters on a site with an embedding provider (Extend > AI providers) and \
             pgvector.",
        )
        .weight(0);
    for (weight, ty) in (0..).zip(types) {
        fieldset = fieldset.child(
            format!("sync_{}", ty.machine_name),
            FormElement::checkbox()
                .title(words(
                    "{type} ({machine})",
                    &[("type", &ty.label), ("machine", &ty.machine_name)],
                ))
                .default_value(policy.sync_types.contains(&ty.machine_name))
                .weight(weight),
        );
    }
    crate::form::Form::new(EMBEDDING_FORM_ID)
        .action("/admin/config/search/embedding")
        .element("embed_sync", fieldset)
        .element(
            "op",
            FormElement::submit("Save embedding setting").weight(10),
        )
}

/// Read the ticked boxes into a policy. A box for a type the site does not
/// have is refused, so a stale or forged form cannot store a name no type
/// answers to.
fn parse_embedding_form(
    posted: &PostedForm,
    known: &[String],
) -> Result<EmbedPolicy, Vec<ValidationError>> {
    let mut sync_types = Vec::new();
    for (key, value) in &posted.0 {
        // A ticked box posts its value, 1; anything else is not a tick.
        let Some(machine_name) = key.strip_prefix("sync_").filter(|_| value == "1") else {
            continue;
        };
        if !known.iter().any(|k| k == machine_name) {
            return Err(vec![ValidationError::form(
                "A content type in the form no longer exists. Reload the page and try again.",
            )]);
        }
        sync_types.push(machine_name.to_string());
    }
    Ok(EmbedPolicy { sync_types })
}

/// POST /admin/config/search/embedding: save the per type embedding policy,
/// then back to the search settings.
async fn save_embedding(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let known: Vec<String> = state
        .content_types()
        .list_all()
        .await
        .into_iter()
        .map(|t| t.machine_name)
        .collect();
    let parsed = parse_embedding_form(&posted, &known);
    let errors = parsed.as_ref().err().cloned().unwrap_or_default();
    let form_state =
        match super::admin_form::check(&state, &session, &user, &posted, EMBEDDING_FORM_ID, errors)
            .await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return super::admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    let Ok(policy) = parsed else {
        return render_server_error("The embedding setting could not be saved.");
    };

    if let Err(e) = policy.save(state.db()).await {
        tracing::error!(error = %e, "failed to save the embedding policy");
        return render_server_error("The embedding setting could not be saved.");
    }
    tracing::info!(
        log_type = "config",
        user_id = %user.id,
        sync_types = %policy.sync_types.join(","),
        "embedding policy saved"
    );
    super::admin_form::submitted(&state, &user, &form_state, &posted).await;
    flash::set(&session, flash::Level::Status, "Embedding setting saved.").await;
    Redirect::to(SEARCH_SETTINGS).into_response()
}

/// Default backfill batch size when `limit` is not supplied.
const DEFAULT_BACKFILL_LIMIT: i64 = 500;

/// Kernel ceiling on a single backfill batch, so one admin request can never
/// enqueue an unbounded number of jobs.
const MAX_BACKFILL_LIMIT: i64 = 5000;

/// Embedding-state counts, admin only (D-51 observable state).
async fn embed_status(
    State(state): State<AppState>,
    session: Session,
) -> Result<Json<serde_json::Value>, AppError> {
    require_admin_json(&state, &session).await?;

    let counts = embed_index::status_counts(state.db())
        .await
        .map_err(|e| AppError::internal_ctx(e, "aggregate embed status"))?;

    Ok(Json(json!({
        "pending": counts.pending,
        "indexed": counts.indexed,
        "failed": counts.failed,
    })))
}

/// Backfill query parameters.
#[derive(Debug, Deserialize)]
struct BackfillParams {
    /// Maximum items to enqueue this batch (clamped to `MAX_BACKFILL_LIMIT`).
    limit: Option<i64>,
}

/// Enqueue a bounded batch of embed jobs for items missing an embedding for the
/// active model (P11f backfill / model-change re-embed), admin only.
async fn backfill(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Query(params): Query<BackfillParams>,
) -> Result<Json<serde_json::Value>, AppError> {
    require_csrf_header(&session, &headers)
        .await
        .map_err(|_| AppError::forbidden("Invalid or missing CSRF token"))?;
    require_admin_json(&state, &session).await?;

    let limit = params
        .limit
        .unwrap_or(DEFAULT_BACKFILL_LIMIT)
        .clamp(1, MAX_BACKFILL_LIMIT);

    let Some(model) = state.ai_providers().embedding_model().await else {
        return Err(AppError::bad_request(
            "No embedding provider is configured; nothing to backfill",
        ));
    };

    let enqueued = embed_index::enqueue_backfill(state.db(), &model, limit)
        .await
        .map_err(|e| AppError::internal_ctx(e, "enqueue embed backfill"))?;

    tracing::info!(model = %model, enqueued, limit, "embed backfill enqueued");
    Ok(Json(json!({
        "success": true,
        "model": model,
        "enqueued": enqueued,
        "limit": limit,
    })))
}

/// Router for the async-embed admin surface.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/embed/status", get(embed_status))
        .route("/admin/embed/backfill", post(backfill))
        .route("/admin/config/search/embedding", post(save_embedding))
}
