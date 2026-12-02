//! The mail log (BG18 part 2, `docs/design/mail-queue.md` §9).
//!
//! For the network, under `administer site`:
//!
//! - `GET /admin/reports/mail`: every message, filtered by status, kind,
//!   blog, category and recipient, newest first, with a count per status;
//! - `GET /admin/reports/mail/{id}`: one message, its headers, body, attempts
//!   and last error, with **Retry** (`POST .../retry`, a failed or cancelled
//!   message back in the queue) and **Cancel** (`POST .../cancel`, a queued
//!   one);
//! - `GET /admin/reports/mail/suppressions`: the addresses no blog mails, with
//!   **Remove** and a form to add one by hand.
//!
//! For a blog owner, under `view own blog mail` and an active membership of
//! the blog (`user_tenant`): `GET /admin/mail`, the same list for the blog the
//! request is for and no other, without message bodies or the suppression
//! list. Every form is built through the form pipeline (`admin_form`):
//! the filters are GET forms, every action a POST checked against its form's
//! token and saved state; nothing needs JavaScript.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Form, Router};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::form::FormElement;
use crate::i18n::UiMessage;
use crate::models::User;
use crate::models::tenant::TenantContext;
use crate::services::mail_log::{self, KINDS, MailFilter, STATUSES};
use crate::state::AppState;

use super::admin_form;
use super::admin_list::{ListQuery, PER_PAGE};
use super::admin_nav::AdminText;
use super::flash;
use super::helpers::{
    render_admin_template, render_error, render_forbidden, render_not_found, render_server_error,
    require_permission,
};

/// What the network pages take.
const NETWORK_PERMISSION: &str = "administer site";

/// What the blog owner page takes, with a membership of the blog.
const OWNER_PERMISSION: &str = "view own blog mail";

/// Longest filter value kept, in characters.
const MAX_FILTER_CHARS: usize = 320;

/// The network list's address.
const NETWORK_PATH: &str = "/admin/reports/mail";

/// The blog owner list's address.
const OWNER_PATH: &str = "/admin/mail";

/// The suppression list's address.
const SUPPRESSIONS_PATH: &str = "/admin/reports/mail/suppressions";

/// The message page's Retry form.
const RETRY_FORM_ID: &str = "mail_retry_form";

/// The message page's Cancel form.
const CANCEL_FORM_ID: &str = "mail_cancel_form";

/// The form the suppression list's Remove buttons submit: one for the whole
/// table, each button naming its address.
const REMOVE_FORM_ID: &str = "mail_suppression_remove_form";

/// The form that suppresses an address by hand.
const SUPPRESS_FORM_ID: &str = "mail_suppress_form";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/reports/mail", get(network_list))
        .route(
            "/admin/reports/mail/suppressions",
            get(suppression_list).post(suppress_address),
        )
        .route(
            "/admin/reports/mail/suppressions/remove",
            post(remove_suppression),
        )
        .route("/admin/reports/mail/{id}", get(message_detail))
        .route("/admin/reports/mail/{id}/retry", post(retry_message))
        .route("/admin/reports/mail/{id}/cancel", post(cancel_message))
        .route("/admin/mail", get(owner_list))
}

/// The list's own filters, beside the listing pattern's text filter (`q`),
/// which on these pages is the recipient address.
#[derive(Debug, Default)]
struct MailQuery {
    status: String,
    kind: String,
    blog: String,
    category: String,
    recipient: String,
}

impl MailQuery {
    fn from_params(params: &HashMap<String, String>) -> Self {
        let get = |name: &str| params.get(name).cloned().unwrap_or_default();
        Self {
            status: get("status"),
            kind: get("kind"),
            blog: get("blog"),
            category: get("category"),
            recipient: get("q"),
        }
    }
}

/// A filter value, trimmed and bounded, or `None` when empty.
fn text_filter(value: &str) -> Option<String> {
    Some(
        value
            .trim()
            .chars()
            .take(MAX_FILTER_CHARS)
            .collect::<String>(),
    )
    .filter(|v| !v.is_empty())
}

/// `value` when it is one of `allowed`.
fn choice(value: &str, allowed: &[&str]) -> Option<String> {
    allowed.contains(&value).then(|| value.to_string())
}

impl MailQuery {
    /// The filter this query asks for. `tenant` is the owner view's blog,
    /// which no query string can change.
    fn filter(&self, tenant: Option<Uuid>) -> MailFilter {
        MailFilter {
            tenant: tenant.or_else(|| Uuid::parse_str(self.blog.trim()).ok()),
            status: choice(&self.status, STATUSES),
            kind: choice(&self.kind, KINDS),
            category: text_filter(&self.category),
            recipient: text_filter(&self.recipient),
        }
    }
}

/// The query string that keeps `filter` across the status links, without
/// the status (each link sets its own) and without the page.
fn filter_qs(filter: &MailFilter, owner: bool) -> String {
    let mut pairs: Vec<(&str, String)> = Vec::new();
    if !owner && let Some(tenant) = filter.tenant {
        pairs.push(("blog", tenant.to_string()));
    }
    for (name, value) in [
        ("kind", &filter.kind),
        ("category", &filter.category),
        ("q", &filter.recipient),
    ] {
        if let Some(value) = value {
            pairs.push((name, value.clone()));
        }
    }
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// The English word for a status, translated by the template and the
/// status select.
fn status_label(status: &str) -> &'static str {
    match status {
        "queued" => "Queued",
        "sending" => "Sending",
        "sent" => "Sent",
        "failed" => "Failed",
        "suppressed" => "Suppressed",
        "cancelled" => "Cancelled",
        _ => "Unknown",
    }
}

/// A status as a listing shows it (`list::status`): its word, and a failure
/// stands out, a suppressed message asks for a look, the rest are quiet.
fn status_view(status: &str) -> serde_json::Value {
    let kind = match status {
        "failed" => "problem",
        "suppressed" => "attention",
        _ => "done",
    };
    serde_json::json!({"label": status_label(status), "kind": kind})
}

/// The English word for a kind of mail.
fn kind_label(kind: &str) -> &'static str {
    match kind {
        "transactional" => "Transactional",
        "bulk" => "Bulk",
        _ => "Unknown",
    }
}

/// Render the list for `filter`: the network's (`owner: false`) or a blog
/// owner's.
async fn render_list(
    state: &AppState,
    session: &Session,
    user: &User,
    params: &HashMap<String, String>,
    filter: MailFilter,
    owner: bool,
) -> Response {
    let viewer = super::helpers::user_context_for(state, user).await;
    let query = ListQuery::from_params(params);
    let pool = state.db();
    let rows = mail_log::list(pool, &filter, PER_PAGE, query.offset());
    let counts = mail_log::status_counts(pool, &filter);
    // The blog filter's choices; the owner view has no blog filter.
    let blogs = async {
        if owner {
            Ok(Vec::new())
        } else {
            mail_log::blogs(pool).await
        }
    };
    let (rows, counts, blogs) = match tokio::try_join!(rows, counts, blogs) {
        Ok(found) => found,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the mail outbox");
            return render_server_error("The mail log could not be read.");
        }
    };
    let total: i64 = match &filter.status {
        Some(status) => counts
            .iter()
            .find(|(s, _)| s == status)
            .map_or(0, |(_, n)| *n),
        None => counts.iter().map(|(_, n)| n).sum(),
    };
    let path = if owner { OWNER_PATH } else { NETWORK_PATH };

    let status_options: Vec<(String, String)> = STATUSES
        .iter()
        .map(|s| ((*s).to_string(), status_label(s).to_string()))
        .collect();
    let kind_options: Vec<(String, String)> = KINDS
        .iter()
        .map(|k| ((*k).to_string(), kind_label(k).to_string()))
        .collect();
    let mut fields = vec![
        (
            "status",
            FormElement::select(status_options)
                .title("Status")
                .placeholder("- Any -")
                .default_value(filter.status.clone().unwrap_or_default()),
        ),
        (
            "kind",
            FormElement::select(kind_options)
                .title("Kind")
                .placeholder("- Any -")
                .default_value(filter.kind.clone().unwrap_or_default()),
        ),
    ];
    if !owner {
        // A blog's name is data, as the site log's types are.
        let blog_options: Vec<(String, String)> = blogs
            .iter()
            .map(|(id, name)| (id.to_string(), name.clone()))
            .collect();
        fields.push((
            "blog",
            FormElement::select(blog_options)
                .title("Blog")
                .placeholder("- Any -")
                .default_value(filter.tenant.map(|t| t.to_string()).unwrap_or_default()),
        ));
    }
    fields.push((
        "category",
        FormElement::input("text")
            .title("Category")
            .default_value(filter.category.clone().unwrap_or_default()),
    ));
    let list = query.view(total, rows.len(), None);
    let forms = match super::admin_list::render_forms(
        state,
        session,
        user,
        &list,
        path,
        "Filter the mail log",
        "Recipient address",
        fields,
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let states: HashMap<String, serde_json::Value> = rows
        .iter()
        .map(|m| (m.id.to_string(), status_view(&m.status)))
        .collect();

    let mut context = tera::Context::new();
    context.insert("owner", &owner);
    context.insert(
        "retention_days",
        &state
            .email()
            .map_or(90, |email| email.config().log_retention_days),
    );
    context.insert("list", &list);
    forms.insert_into(&mut context);
    context.insert("rows", &rows);
    context.insert("states", &states);
    context.insert(
        "counts",
        &counts
            .iter()
            .map(|(status, count)| {
                serde_json::json!({"status": status, "label": status_label(status), "count": count})
            })
            .collect::<Vec<_>>(),
    );
    context.insert("all_count", &counts.iter().map(|(_, n)| n).sum::<i64>());
    context.insert("status_filter", &filter.status.clone().unwrap_or_default());
    context.insert("filter_qs", &filter_qs(&filter, owner));
    context.insert("path", path);
    render_admin_template(state, &viewer, "admin/reports/mail.html", context).await
}

/// GET /admin/reports/mail
async fn network_list(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, NETWORK_PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let filter = MailQuery::from_params(&params).filter(None);
    render_list(&state, &session, &user, &params, filter, false).await
}

/// Whether `user` may see `tenant`'s mail as its owner: the permission, and
/// an active membership of the blog. An administrator may see every blog's.
async fn owns_blog(state: &AppState, user: &User, tenant: Uuid) -> anyhow::Result<bool> {
    if user.is_admin {
        return Ok(true);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_tenant \
         WHERE user_id = $1 AND tenant_id = $2 AND is_active IS TRUE)",
    )
    .bind(user.id)
    .bind(tenant)
    .fetch_one(state.db())
    .await?)
}

/// GET /admin/mail: the blog owner's list, for the blog the request is for.
async fn owner_list(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, OWNER_PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let tenant = tenant.map_or_else(TenantContext::default_tenant, |Extension(t)| t);
    match owns_blog(&state, &user, tenant.id).await {
        Ok(true) => {}
        Ok(false) => return render_forbidden("You are not an owner of this blog."),
        Err(e) => {
            tracing::error!(error = %e, "failed to check blog membership");
            return render_server_error("The mail log could not be read.");
        }
    }
    let filter = MailQuery::from_params(&params).filter(Some(tenant.id));
    render_list(&state, &session, &user, &params, filter, true).await
}

/// A one button form posting to `action`.
fn button_form(form_id: &str, action: String, label: &str, class: &str) -> crate::form::Form {
    crate::form::Form::new(form_id).action(action).element(
        "op",
        FormElement::submit(label)
            .attribute("class", class)
            .weight(10),
    )
}

/// GET /admin/reports/mail/{id}
async fn message_detail(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<i64>,
) -> Response {
    let user = match require_permission(&state, &session, NETWORK_PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let message = match mail_log::detail(state.db(), id).await {
        Ok(Some(message)) => message,
        Ok(None) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, id, "failed to read a mail message");
            return render_server_error("The message could not be read.");
        }
    };
    let message_id = state.email().map(|email| email.message_id(id));
    let can_retry = matches!(message.row.status.as_str(), "failed" | "cancelled")
        && message.text_body.is_some();
    let can_cancel = message.row.status == "queued";
    let text = AdminText::for_page(&state, &viewer, NETWORK_PATH).await;
    let mut actions = String::new();
    for (wanted, form) in [
        (
            can_retry,
            button_form(
                RETRY_FORM_ID,
                format!("{NETWORK_PATH}/{id}/retry"),
                "Retry",
                "button--primary",
            ),
        ),
        (
            can_cancel,
            button_form(
                CANCEL_FORM_ID,
                format!("{NETWORK_PATH}/{id}/cancel"),
                "Cancel this message",
                "button--secondary",
            ),
        ),
    ] {
        if !wanted {
            continue;
        }
        match admin_form::render_in(&state, &session, &viewer, &text, form, &[]).await {
            Ok(html) => actions.push_str(&html),
            Err(response) => return response,
        }
    }

    let mut context = tera::Context::new();
    context.insert("state", &status_view(&message.row.status));
    context.insert("kind_label", kind_label(&message.row.kind));
    context.insert("message", &message);
    context.insert("message_id", &message_id);
    context.insert("actions", &actions);
    context.insert("path", NETWORK_PATH);
    render_admin_template(&state, &viewer, "admin/reports/mail-detail.html", context).await
}

/// The two things an administrator can do to one message.
#[derive(Debug, Clone, Copy)]
enum Action {
    Retry,
    Cancel,
}

/// Run a Retry or Cancel and go back to the message with what happened.
async fn act(
    state: &AppState,
    session: &Session,
    id: i64,
    posted: PostedForm,
    action: Action,
) -> Response {
    let user = match require_permission(state, session, NETWORK_PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let form_id = match action {
        Action::Retry => RETRY_FORM_ID,
        Action::Cancel => CANCEL_FORM_ID,
    };
    let form_state =
        match admin_form::check(state, session, &user, &posted, form_id, Vec::new()).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    let done = match action {
        Action::Retry => mail_log::retry(state.db(), id).await,
        Action::Cancel => mail_log::cancel(state.db(), id).await,
    };
    let (level, message) = match (action, done) {
        (Action::Retry, Ok(true)) => {
            if let Some(email) = state.email() {
                email.wake();
            }
            (flash::Level::Status, "The message is queued again.")
        }
        (Action::Retry, Ok(false)) => (
            flash::Level::Error,
            "This message cannot be retried: it is not failed or cancelled, or its body was cleared.",
        ),
        (Action::Cancel, Ok(true)) => (flash::Level::Status, "The message is cancelled."),
        (Action::Cancel, Ok(false)) => (
            flash::Level::Error,
            "This message cannot be cancelled: it is no longer queued.",
        ),
        (_, Err(e)) => {
            tracing::error!(error = %e, id, ?action, "a mail log action failed");
            return render_server_error("The message could not be changed.");
        }
    };
    admin_form::submitted(state, &user, &form_state, &posted).await;
    tracing::info!(user_id = %user.id, id, ?action, "mail log action");
    flash::set(session, level, UiMessage::new(message)).await;
    Redirect::to(&format!("{NETWORK_PATH}/{id}")).into_response()
}

/// POST /admin/reports/mail/{id}/retry
async fn retry_message(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<i64>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    act(&state, &session, id, PostedForm(pairs), Action::Retry).await
}

/// POST /admin/reports/mail/{id}/cancel
async fn cancel_message(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<i64>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    act(&state, &session, id, PostedForm(pairs), Action::Cancel).await
}

/// The English words for why an address is on the list.
fn reason_label(reason: &str) -> &'static str {
    match reason {
        "hard_bounce" => "hard bounce",
        "complaint" => "spam complaint",
        _ => "added by hand",
    }
}

/// GET /admin/reports/mail/suppressions
async fn suppression_list(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, NETWORK_PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let query = ListQuery::from_params(&params);
    let address = text_filter(&query.q);
    let (entries, total) = match mail_log::suppressions(
        state.db(),
        address.as_deref(),
        PER_PAGE,
        query.offset(),
    )
    .await
    {
        Ok(found) => found,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the suppression list");
            return render_server_error("The suppression list could not be read.");
        }
    };
    let list = query.view(total, entries.len(), None);
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        SUPPRESSIONS_PATH,
        "Find a suppressed address",
        "Address",
        Vec::new(),
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let text = AdminText::for_page(&state, &viewer, SUPPRESSIONS_PATH).await;
    // The Remove buttons' form, only where there are buttons.
    let remove_form = if entries.is_empty() {
        String::new()
    } else {
        let form = crate::form::Form::new(REMOVE_FORM_ID)
            .action("/admin/reports/mail/suppressions/remove")
            .attribute("hidden", "hidden");
        match admin_form::render_in(&state, &session, &viewer, &text, form, &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        }
    };
    let suppress_form = crate::form::Form::new(SUPPRESS_FORM_ID)
        .action(SUPPRESSIONS_PATH)
        .element(
            "address",
            FormElement::input("email")
                .title("Address")
                .required()
                .attribute("autocomplete", "off")
                .attribute("spellcheck", "false")
                .weight(0),
        )
        .element(
            "suppress",
            FormElement::submit("Suppress")
                .attribute("class", "button--primary")
                .weight(10),
        );
    let suppress_form =
        match admin_form::render_in(&state, &session, &viewer, &text, suppress_form, &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        };
    let reasons: HashMap<String, &'static str> = entries
        .iter()
        .map(|s| (s.address.clone(), reason_label(&s.reason)))
        .collect();

    let mut context = tera::Context::new();
    context.insert("list", &list);
    forms.insert_into(&mut context);
    context.insert("entries", &entries);
    context.insert("reasons", &reasons);
    context.insert("remove_form", &remove_form);
    context.insert("remove_form_id", REMOVE_FORM_ID);
    context.insert("suppress_form", &suppress_form);
    context.insert("path", SUPPRESSIONS_PATH);
    render_admin_template(
        &state,
        &viewer,
        "admin/reports/mail-suppressions.html",
        context,
    )
    .await
}

/// Check the permission and form of a suppression submission, and its
/// address.
async fn suppression_form(
    state: &AppState,
    session: &Session,
    posted: &PostedForm,
    form_id: &str,
) -> Result<(User, crate::form::FormState, String), Response> {
    let user = require_permission(state, session, NETWORK_PERMISSION).await?;
    let form_state =
        match admin_form::check(state, session, &user, posted, form_id, Vec::new()).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return Err(admin_form::refused(&errors)),
            Err(Err(response)) => return Err(response),
        };
    let address = posted
        .0
        .iter()
        .find(|(k, _)| k == "address")
        .map(|(_, v)| v.trim().to_lowercase())
        .unwrap_or_default();
    if address.is_empty() || address.len() > MAX_FILTER_CHARS {
        return Err(render_error("Enter an email address."));
    }
    Ok((user, form_state, address))
}

/// POST /admin/reports/mail/suppressions: stop all mail to an address.
async fn suppress_address(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, form_state, address) =
        match suppression_form(&state, &session, &posted, SUPPRESS_FORM_ID).await {
            Ok(found) => found,
            Err(refusal) => return refusal,
        };
    if address.parse::<lettre::Address>().is_err() {
        return render_error("That is not an email address.");
    }
    let message = match mail_log::suppress(state.db(), &address).await {
        Ok(true) => UiMessage::new("No blog will mail {address} until it is removed here."),
        Ok(false) => UiMessage::new("{address} was already on the list."),
        Err(e) => {
            tracing::error!(error = %e, "failed to add a suppression");
            return render_server_error("The address could not be added.");
        }
    }
    .arg("address", address);
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    tracing::info!(user_id = %user.id, "mail suppression added by hand");
    flash::set(&session, flash::Level::Status, message).await;
    Redirect::to(SUPPRESSIONS_PATH).into_response()
}

/// POST /admin/reports/mail/suppressions/remove
async fn remove_suppression(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, form_state, address) =
        match suppression_form(&state, &session, &posted, REMOVE_FORM_ID).await {
            Ok(found) => found,
            Err(refusal) => return refusal,
        };
    let message = match mail_log::unsuppress(state.db(), &address).await {
        Ok(true) => UiMessage::new("{address} can be mailed again."),
        Ok(false) => UiMessage::new("{address} was not on the list."),
        Err(e) => {
            tracing::error!(error = %e, "failed to remove a suppression");
            return render_server_error("The address could not be removed.");
        }
    }
    .arg("address", address);
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    tracing::info!(user_id = %user.id, "mail suppression removed");
    flash::set(&session, flash::Level::Status, message).await;
    Redirect::to(SUPPRESSIONS_PATH).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owner_view_cannot_be_pointed_at_another_blog() {
        let own = Uuid::from_u128(1);
        let other = Uuid::from_u128(2);
        let query = MailQuery {
            blog: other.to_string(),
            ..MailQuery::default()
        };
        assert_eq!(query.filter(Some(own)).tenant, Some(own));
        assert_eq!(query.filter(None).tenant, Some(other));
    }

    #[test]
    fn unknown_statuses_and_kinds_filter_nothing() {
        let query = MailQuery {
            status: "deleted".to_string(),
            kind: "spam".to_string(),
            category: "  ".to_string(),
            ..MailQuery::default()
        };
        let filter = query.filter(None);
        assert_eq!(filter.status, None);
        assert_eq!(filter.kind, None);
        assert_eq!(filter.category, None);
    }

    #[test]
    fn the_pager_keeps_every_filter_but_status() {
        let filter = MailFilter {
            tenant: Some(Uuid::from_u128(3)),
            status: Some("failed".to_string()),
            kind: Some("bulk".to_string()),
            category: None,
            recipient: Some("a+b@x.test".to_string()),
        };
        let qs = filter_qs(&filter, false);
        assert!(qs.contains("blog=00000000-0000-0000-0000-000000000003"));
        assert!(qs.contains("kind=bulk"));
        assert!(qs.contains("q=a%2Bb%40x.test"));
        assert!(!qs.contains("status"));
        assert!(!filter_qs(&filter, true).contains("blog="));
    }
}
