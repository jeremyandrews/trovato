//! Admin routes for webhook endpoints (B93b).
//!
//! Registered only while `trovato_webhooks` is enabled; see
//! [`super::gated_plugin_routes`]. Every route takes `administer webhooks`.
//! The add and edit form, the delete confirmation and the row buttons (send a
//! test event, rotate the secret, redeliver) are all built and checked by the
//! form pipeline (`routes::admin_form`), so each carries a CSRF token.
//!
//! The pages read and write the plugin's own tables, `webhook` and
//! `webhook_delivery`, and queue jobs in the exact shape the plugin's write
//! taps push (`{ "webhook_id", "event", "payload" }` on the plugin's
//! `webhook_delivery` queue), so the plugin's `tap_queue_worker` delivers a
//! test event or a redelivery the way it delivers any other.
//!
//! A secret is made here (32 random bytes, hex), kept in `webhook.secret`
//! and shown once, on the page after an add or a rotation, through the
//! session. It is never rendered again, logged or audited.

use crate::routes::routing::{Erase as _, get};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form as PostedBody, Router};
use rand::RngCore;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::Row;
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::form::{Form, FormElement, ValidationError};
use crate::models::User;
use crate::state::AppState;

use super::admin_form;
use super::helpers::{
    render_admin_template, render_error, render_not_found, render_server_error, require_permission,
};

/// The permission every webhook screen takes.
const ADMINISTER: &str = "administer webhooks";

/// The plugin these pages belong to, and the owner of the queue rows.
const PLUGIN: &str = crate::plugin::names::WEBHOOKS;

/// The plugin's delivery queue.
const QUEUE: &str = "webhook_delivery";

/// The endpoint list, under which every webhook screen hangs.
const BASE: &str = "/admin/config/webhooks";

/// The add and edit form.
const WEBHOOK_FORM_ID: &str = "webhook_form";

/// The form the row buttons (test, rotate, redeliver) join.
const ACTIONS_FORM_ID: &str = "webhook_actions_form";

/// The form that confirms deleting an endpoint.
const DELETE_FORM_ID: &str = "webhook_delete_form";

/// The session key under which a new secret waits for its one display.
const SECRET_KEY: &str = "webhook_new_secret";

/// The event a test event carries. The plugin sends it to the endpoint whatever
/// events the endpoint lists.
const PING: &str = "webhook.ping";

/// The events an endpoint may list: what the plugin's write taps send.
const EVENTS: &[&str] = &[
    "item.insert",
    "item.update",
    "item.delete",
    "comment.insert",
    "comment.update",
    "comment.delete",
    "user.insert",
    "user.update",
    "user.delete",
];

/// The longest name and URL the table holds.
const NAME_MAX: usize = 255;
const URL_MAX: usize = 2048;

/// How much of a response the log shows per row.
const RESPONSE_SHOWN: i64 = 160;

/// What the endpoint form's fields hold.
#[derive(Debug)]
struct WebhookValues {
    name: String,
    url: String,
    events: Vec<String>,
    active: bool,
}

impl Default for WebhookValues {
    fn default() -> Self {
        Self {
            name: String::new(),
            url: String::new(),
            events: Vec::new(),
            active: true,
        }
    }
}

/// An endpoint as the list shows it. Never carries the secret.
#[derive(Debug, Serialize)]
struct WebhookRow {
    id: Uuid,
    name: String,
    url: String,
    events: Vec<String>,
    active: bool,
    last_status: Option<String>,
    last_kind: &'static str,
}

/// One delivery as the log shows it.
#[derive(Debug, Serialize)]
struct DeliveryRow {
    id: String,
    event: String,
    status: String,
    kind: &'static str,
    status_code: Option<i16>,
    attempts: i16,
    duration_ms: Option<i32>,
    created: i64,
    response: String,
}

/// The pill kind for a delivery status.
fn kind_of(status: &str) -> &'static str {
    match status {
        "sent" => "done",
        "retrying" => "attention",
        _ => "problem",
    }
}

/// A 32 byte secret from the operating system's random source, as hex.
fn generate_secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

// =============================================================================
// Forms
// =============================================================================

fn webhook_form(action: &str, values: &WebhookValues, editing: bool, cancel: String) -> Form {
    let options = EVENTS
        .iter()
        .map(|e| ((*e).to_string(), (*e).to_string()))
        .collect();
    Form::new(WEBHOOK_FORM_ID)
        .action(action)
        .element(
            "name",
            FormElement::textfield()
                .title("Name")
                .description("What you call this endpoint, for example Search indexer.")
                .default_value(values.name.clone())
                .max_length(NAME_MAX)
                .required()
                .weight(0),
        )
        .element(
            "url",
            FormElement::textfield()
                .title("URL")
                .description(
                    "Where each event is sent with a POST. It must start with https://. An \
                     address on a private network or this machine, which may start with \
                     http://, works only when the site's operator has allowed it in \
                     PLUGIN_HTTP_PRIVATE_ALLOW.",
                )
                .attribute("spellcheck", "false")
                .attribute("autocapitalize", "none")
                .default_value(values.url.clone())
                .max_length(URL_MAX)
                .required()
                .weight(1),
        )
        .element(
            "events",
            FormElement::checkboxes(options)
                .title("Events")
                .description("The endpoint is sent each event chosen here and no other.")
                .default_value(json!(values.events))
                .data_options()
                .required()
                .weight(2),
        )
        .element(
            "active",
            FormElement::checkbox()
                .title("Active")
                .description("An endpoint that is not active is sent nothing.")
                .default_value(values.active)
                .weight(3),
        )
        .element(
            "op",
            FormElement::submit(if editing {
                "Save changes"
            } else {
                "Add endpoint"
            })
            .suffix(cancel)
            .weight(10),
        )
}

/// The form every row button joins: a token and nothing else.
fn actions_form() -> Form {
    Form::new(ACTIONS_FORM_ID).action(BASE)
}

fn delete_form_for(id: Uuid, cancel: String) -> Form {
    Form::new(DELETE_FORM_ID)
        .action(format!("{BASE}/{id}/delete"))
        .element(
            "op",
            FormElement::submit("Delete")
                .attribute("class", "button--danger")
                .suffix(cancel)
                .weight(10),
        )
}

async fn cancel_link(state: &AppState, user: &User, path: &str) -> String {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, path).await;
    format!(
        r#"<a href="{BASE}" class="button button--secondary">{}</a>"#,
        text.html("Cancel", &[])
    )
}

/// What the form posted, and the errors that keep it from saving.
fn read_webhook(state: &AppState, posted: &PostedForm) -> (WebhookValues, Vec<ValidationError>) {
    let values = WebhookValues {
        name: posted.get("name").unwrap_or_default().trim().to_string(),
        url: posted.get("url").unwrap_or_default().trim().to_string(),
        events: posted
            .checkbox_values("events")
            .into_iter()
            .filter(|e| EVENTS.contains(e))
            .map(str::to_string)
            .fold(Vec::new(), |mut all, e| {
                if !all.contains(&e) {
                    all.push(e);
                }
                all
            }),
        active: posted.contains("active"),
    };
    let mut errors = Vec::new();
    if values.name.is_empty() {
        errors.push(ValidationError::field("name", "Name is required."));
    } else if values.name.chars().count() > NAME_MAX {
        errors.push(ValidationError::field("name", "Name is too long."));
    }
    if let Some(message) = url_problem(state, &values.url) {
        errors.push(ValidationError::field("url", message));
    }
    // The checkboxes only offer the known events; anything else posted is a
    // forged value, refused the same as none chosen.
    let posted_any = posted.checkbox_values("events");
    if values.events.is_empty() || values.events.len() < posted_any.len() {
        errors.push(ValidationError::field(
            "events",
            "Choose at least one event, from the list.",
        ));
    }
    (values, errors)
}

/// Why the plugin could not send to `url`, or `None` when it can.
///
/// `https` always passes. `http` passes only for a destination the operator
/// named in `PLUGIN_HTTP_PRIVATE_ALLOW` for this plugin: anything else the
/// kernel's HTTP host function would refuse at send time.
fn url_problem(state: &AppState, url: &str) -> Option<&'static str> {
    if url.is_empty() {
        return Some("URL is required.");
    }
    if url.len() > URL_MAX {
        return Some("URL is too long.");
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return Some("URL is not a web address. Write it as https://example.com/hook.");
    };
    if parsed.host_str().is_none() || !parsed.username().is_empty() || parsed.password().is_some() {
        return Some("URL needs a host and no user name or password.");
    }
    match parsed.scheme() {
        "https" => None,
        "http" if state.plugin_http_private_allowed(PLUGIN, &parsed) => None,
        "http" => Some(
            "URL must start with https://. An http:// address works only when the \
             operator has allowed it in PLUGIN_HTTP_PRIVATE_ALLOW.",
        ),
        _ => Some("URL must start with https://."),
    }
}

// =============================================================================
// Data
// =============================================================================

async fn load(state: &AppState, id: Uuid) -> Result<WebhookValues, Response> {
    let row = sqlx::query("SELECT name, url, events, active FROM webhook WHERE id = $1")
        .bind(id)
        .fetch_optional(state.db())
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "failed to load webhook");
            render_server_error("Failed to load the endpoint.")
        })?
        .ok_or_else(render_not_found)?;
    let events: Value = row.get("events");
    Ok(WebhookValues {
        name: row.get("name"),
        url: row.get("url"),
        events: events
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| e.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        active: row.get("active"),
    })
}

fn failed(what: &str, e: &sqlx::Error) -> Response {
    tracing::error!(error = %e, "failed to {what}");
    render_server_error(&format!("Failed to {what}."))
}

/// Queue one delivery job for the plugin's worker.
async fn queue_delivery(
    state: &AppState,
    webhook_id: Uuid,
    event: &str,
    payload: &Value,
) -> Result<(), sqlx::Error> {
    let job = json!({ "webhook_id": webhook_id.to_string(), "event": event, "payload": payload });
    crate::host::enqueue_kernel_job(state.db(), PLUGIN, QUEUE, &job, 0, 0).await
}

/// Keep `secret` for the next list page to show once.
async fn stash_secret(session: &Session, name: &str, secret: &str) {
    if let Err(e) = session
        .insert(SECRET_KEY, json!({ "name": name, "secret": secret }))
        .await
    {
        tracing::error!(error = %e, "could not keep a new webhook secret for display");
    }
}

// =============================================================================
// Handlers
// =============================================================================

/// GET /admin/config/webhooks
async fn list_webhooks(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let rows = match sqlx::query(
        "SELECT w.id, w.name, w.url, w.events, w.active, \
           (SELECT d.status FROM webhook_delivery d WHERE d.webhook_id = w.id::text \
            ORDER BY d.created DESC, d.id LIMIT 1) AS last_status \
         FROM webhook w ORDER BY w.name, w.id",
    )
    .fetch_all(state.db())
    .await
    {
        Ok(rows) => rows,
        Err(e) => return failed("list the endpoints", &e),
    };
    let webhooks: Vec<WebhookRow> = rows
        .into_iter()
        .map(|row| {
            let events: Value = row.get("events");
            let last_status: Option<String> = row.get("last_status");
            WebhookRow {
                id: row.get("id"),
                name: row.get("name"),
                url: row.get("url"),
                events: events
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|e| e.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                active: row.get("active"),
                last_kind: last_status.as_deref().map_or("", kind_of),
                last_status,
            }
        })
        .collect();

    // The one display of a new secret: taken out of the session as it is shown.
    let fresh: Option<Value> = session.remove(SECRET_KEY).await.ok().flatten();

    let viewer = super::helpers::user_context_for(&state, &user).await;
    let form_html = match admin_form::render(&state, &session, &user, actions_form(), &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("webhooks", &webhooks);
    context.insert("actions_form", &form_html);
    context.insert("actions_form_id", ACTIONS_FORM_ID);
    context.insert("new_secret", &fresh);
    context.insert("path", BASE);
    render_admin_template(&state, &viewer, "admin/webhooks.html", context).await
}

async fn render_webhook_form(
    state: &AppState,
    session: &Session,
    user: &User,
    editing: Option<Uuid>,
    values: &WebhookValues,
    errors: &[ValidationError],
) -> Response {
    let action = match editing {
        Some(id) => format!("{BASE}/{id}/edit"),
        None => format!("{BASE}/add"),
    };
    let cancel = cancel_link(state, user, &action).await;
    let form_html = match admin_form::render(
        state,
        session,
        user,
        webhook_form(&action, values, editing.is_some(), cancel),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("editing", &editing.is_some());
    context.insert("form", &form_html);
    context.insert("path", &action);
    render_admin_template(state, &viewer, "admin/webhook-form.html", context).await
}

/// GET /admin/config/webhooks/add
async fn add_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    render_webhook_form(
        &state,
        &session,
        &user,
        None,
        &WebhookValues::default(),
        &[],
    )
    .await
}

/// POST /admin/config/webhooks/add
async fn add_submit(
    State(state): State<AppState>,
    session: Session,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let (values, errors) = read_webhook(&state, &posted);
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, WEBHOOK_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_webhook_form(&state, &session, &user, None, &values, &errors).await;
            }
            Err(Err(response)) => return response,
        };

    let id = Uuid::now_v7();
    let secret = generate_secret();
    let inserted = sqlx::query(
        "INSERT INTO webhook (id, name, url, events, secret, active) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(&values.name)
    .bind(&values.url)
    .bind(json!(values.events))
    .bind(&secret)
    .bind(values.active)
    .execute(state.db())
    .await;
    match inserted {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            stash_secret(&session, &values.name, &secret).await;
            tracing::info!(webhook_id = %id, "webhook endpoint added");
            Redirect::to(BASE).into_response()
        }
        Err(e) => failed("add the endpoint", &e),
    }
}

/// GET /admin/config/webhooks/{id}/edit
async fn edit_form(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let stored = match load(&state, id).await {
        Ok(stored) => stored,
        Err(response) => return response,
    };
    render_webhook_form(&state, &session, &user, Some(id), &stored, &[]).await
}

/// POST /admin/config/webhooks/{id}/edit
async fn edit_submit(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let (values, errors) = read_webhook(&state, &posted);
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, WEBHOOK_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_webhook_form(&state, &session, &user, Some(id), &values, &errors)
                    .await;
            }
            Err(Err(response)) => return response,
        };
    let updated = sqlx::query(
        "UPDATE webhook SET name = $2, url = $3, events = $4, active = $5, \
         changed = EXTRACT(EPOCH FROM NOW())::bigint WHERE id = $1",
    )
    .bind(id)
    .bind(&values.name)
    .bind(&values.url)
    .bind(json!(values.events))
    .bind(values.active)
    .execute(state.db())
    .await;
    match updated {
        Ok(done) if done.rows_affected() > 0 => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(BASE).into_response()
        }
        Ok(_) => render_not_found(),
        Err(e) => failed("save the endpoint", &e),
    }
}

/// GET /admin/config/webhooks/{id}/delete
async fn delete_confirm(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let stored = match load(&state, id).await {
        Ok(stored) => stored,
        Err(response) => return response,
    };
    let path = format!("{BASE}/{id}/delete");
    let cancel = cancel_link(&state, &user, &path).await;
    let form_html =
        match admin_form::render(&state, &session, &user, delete_form_for(id, cancel), &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("name", &stored.name);
    context.insert("form", &form_html);
    context.insert("path", &path);
    render_admin_template(&state, &viewer, "admin/webhook-delete.html", context).await
}

/// POST /admin/config/webhooks/{id}/delete
async fn delete_submit(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, DELETE_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    // The delivery table keeps no foreign key to `webhook`, so its rows go here.
    let removed = async {
        let mut tx = state.db().begin().await?;
        sqlx::query("DELETE FROM webhook_delivery WHERE webhook_id = $1")
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        let done = sqlx::query("DELETE FROM webhook WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok::<u64, sqlx::Error>(done.rows_affected())
    }
    .await;
    match removed {
        Ok(0) => render_not_found(),
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(webhook_id = %id, "webhook endpoint deleted");
            Redirect::to(BASE).into_response()
        }
        Err(e) => failed("delete the endpoint", &e),
    }
}

/// Check a row button's submission: the permission, then the actions form.
async fn action_user(
    state: &AppState,
    session: &Session,
    pairs: Vec<(String, String)>,
) -> Result<(User, crate::form::FormState, PostedForm), Response> {
    let posted = PostedForm(pairs);
    let user = require_permission(state, session, ADMINISTER).await?;
    match admin_form::check(state, session, &user, &posted, ACTIONS_FORM_ID, Vec::new()).await {
        Ok(form_state) => Ok((user, form_state, posted)),
        Err(Ok(errors)) => Err(admin_form::refused(&errors)),
        Err(Err(response)) => Err(response),
    }
}

/// POST /admin/config/webhooks/{id}/rotate
async fn rotate(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let (user, form_state, posted) = match action_user(&state, &session, pairs).await {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let secret = generate_secret();
    let updated = sqlx::query(
        "UPDATE webhook SET secret = $2, changed = EXTRACT(EPOCH FROM NOW())::bigint \
         WHERE id = $1 RETURNING name",
    )
    .bind(id)
    .bind(&secret)
    .fetch_optional(state.db())
    .await;
    match updated {
        Ok(Some(row)) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            stash_secret(&session, &row.get::<String, _>("name"), &secret).await;
            tracing::info!(webhook_id = %id, "webhook secret rotated");
            Redirect::to(BASE).into_response()
        }
        Ok(None) => render_not_found(),
        Err(e) => failed("rotate the secret", &e),
    }
}

/// POST /admin/config/webhooks/{id}/test
async fn send_test(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let (user, form_state, posted) = match action_user(&state, &session, pairs).await {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let stored = match load(&state, id).await {
        Ok(stored) => stored,
        Err(response) => return response,
    };
    if !stored.active {
        return render_error(
            "This endpoint is not active, so a test event would be skipped. Make it active first.",
        );
    }
    let payload = json!({
        "event": PING,
        "delivery": Uuid::new_v4().to_string(),
        "timestamp": chrono::Utc::now().timestamp(),
        "entity": null,
    });
    match queue_delivery(&state, id, PING, &payload).await {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(&format!("{BASE}/{id}/deliveries")).into_response()
        }
        Err(e) => failed("queue the test event", &e),
    }
}

/// GET /admin/config/webhooks/{id}/deliveries
async fn deliveries(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let stored = match load(&state, id).await {
        Ok(stored) => stored,
        Err(response) => return response,
    };
    let mut query = super::admin_list::ListQuery::from_params(&params);
    let owner = id.to_string();
    let total: i64 =
        match sqlx::query_scalar("SELECT COUNT(*) FROM webhook_delivery WHERE webhook_id = $1")
            .bind(&owner)
            .fetch_one(state.db())
            .await
        {
            Ok(total) => total,
            Err(e) => return failed("count the deliveries", &e),
        };
    // A page past the last (history was purged since the link was made) shows the last.
    let per_page = super::admin_list::PER_PAGE;
    query.page = query.page.min(((total + per_page - 1) / per_page).max(1));
    let rows = match sqlx::query(
        "SELECT id, event, status, status_code, attempts, duration_ms, created, \
                LEFT(COALESCE(response, ''), $4) AS response \
         FROM webhook_delivery WHERE webhook_id = $1 \
         ORDER BY created DESC, id LIMIT $2 OFFSET $3",
    )
    .bind(&owner)
    .bind(super::admin_list::PER_PAGE)
    .bind(query.offset())
    .bind(RESPONSE_SHOWN as i32)
    .fetch_all(state.db())
    .await
    {
        Ok(rows) => rows,
        Err(e) => return failed("read the deliveries", &e),
    };
    let list = query.view(total, rows.len(), None);
    let log: Vec<DeliveryRow> = rows
        .into_iter()
        .map(|row| {
            let status: Option<String> = row.get("status");
            let status = status.unwrap_or_else(|| "unknown".to_string());
            DeliveryRow {
                id: row.get("id"),
                event: row.get("event"),
                kind: kind_of(&status),
                status,
                status_code: row.get("status_code"),
                attempts: row.get("attempts"),
                duration_ms: row.get("duration_ms"),
                created: row.get("created"),
                response: row.get("response"),
            }
        })
        .collect();

    let viewer = super::helpers::user_context_for(&state, &user).await;
    let form_html = match admin_form::render(&state, &session, &user, actions_form(), &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("name", &stored.name);
    context.insert("webhook_id", &id);
    context.insert("deliveries", &log);
    context.insert("total", &total);
    context.insert("list", &list);
    context.insert("actions_form", &form_html);
    context.insert("actions_form_id", ACTIONS_FORM_ID);
    context.insert("path", &format!("{BASE}/{id}/deliveries"));
    render_admin_template(&state, &viewer, "admin/webhook-deliveries.html", context).await
}

/// POST /admin/config/webhooks/{id}/deliveries/{delivery}/redeliver
async fn redeliver(
    State(state): State<AppState>,
    session: Session,
    Path((id, delivery)): Path<(Uuid, String)>,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let (user, form_state, posted) = match action_user(&state, &session, pairs).await {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let Ok(delivery) = Uuid::parse_str(&delivery) else {
        return render_not_found();
    };
    match load(&state, id).await {
        Ok(stored) if stored.active => {}
        Ok(_) => {
            return render_error(
                "This endpoint is not active, so a redelivery would be skipped. Make it active first.",
            );
        }
        Err(response) => return response,
    }
    let row = match sqlx::query(
        "SELECT event, payload FROM webhook_delivery WHERE id = $1 AND webhook_id = $2",
    )
    .bind(delivery.to_string())
    .bind(id.to_string())
    .fetch_optional(state.db())
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return render_not_found(),
        Err(e) => return failed("read the delivery", &e),
    };
    let event: String = row.get("event");
    let stored: String = row.get("payload");
    let Ok(mut payload) = serde_json::from_str::<Value>(&stored) else {
        return render_error("The stored payload of this delivery cannot be read.");
    };
    payload["delivery"] = json!(Uuid::new_v4().to_string());
    payload["timestamp"] = json!(chrono::Utc::now().timestamp());
    match queue_delivery(&state, id, &event, &payload).await {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(&format!("{BASE}/{id}/deliveries")).into_response()
        }
        Err(e) => failed("queue the redelivery", &e),
    }
}

// =============================================================================
// Router
// =============================================================================

/// The webhook admin routes.
pub fn router() -> Router<AppState> {
    use crate::routes::routing::post;
    Router::new()
        .route(BASE, get(list_webhooks))
        .route("/admin/config/webhooks/add", get(add_form).post(add_submit.erased()))
        .route(
            "/admin/config/webhooks/{id}/edit",
            get(edit_form).post(edit_submit.erased()),
        )
        .route(
            "/admin/config/webhooks/{id}/delete",
            get(delete_confirm).post(delete_submit.erased()),
        )
        .route("/admin/config/webhooks/{id}/rotate", post(rotate))
        .route("/admin/config/webhooks/{id}/test", post(send_test))
        .route("/admin/config/webhooks/{id}/deliveries", get(deliveries))
        .route(
            "/admin/config/webhooks/{id}/deliveries/{delivery}/redeliver",
            post(redeliver),
        )
        // Not found where the page does not exist (BG102, `admin_nav::At`).
        .layer(axum::middleware::from_fn(super::admin_nav::only_where_it_exists))
}
