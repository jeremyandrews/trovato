//! The pages about OAuth clients (B419g): who may ask, for an administrator, and
//! whom I let in, for a person.
//!
//! Registered only while `trovato_oauth2` is enabled ([`super::gated_plugin_routes`]).
//!
//! - `/admin/config/oauth` lists the clients that introduced themselves, each
//!   with the address it receives codes at and a way to revoke it, the clients
//!   an administrator configured, and the switch for registration. It takes
//!   `administer oauth clients`.
//! - `/user/connected-apps` lists what the signed in person consented to, each
//!   with a way to take it back.
//!
//! Every change is a tool ([`crate::tools::oauth_ops`]).

use std::collections::HashMap;

use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Form as PostedBody, Router};
use serde::Serialize;
use serde_json::json;
use tower_sessions::Session;
use uuid::Uuid;

use super::account::{AccountRoute, Param};
use super::admin_list::{ListQuery, PER_PAGE};
use super::helpers::{
    self, render_admin_template, render_not_found, render_server_error, require_permission,
};
use super::{admin_form, flash, web_tool};
use crate::content::submission::PostedForm;
use crate::form::{Form, FormElement};
use crate::models::User;
use crate::services::{oauth, oauth_client};
use crate::state::AppState;
use crate::tools::ToolError;
use crate::tools::oauth_ops::{
    ADMINISTER, OAUTH_CLIENT_REVOKE, OAUTH_CONSENT_REVOKE, OAUTH_REGISTRATION_SET,
};

/// The clients page.
const BASE: &str = "/admin/config/oauth";
/// The account page.
const CONNECTED: &str = "/user/connected-apps";

const REGISTRATION_FORM_ID: &str = "oauth_registration_form";
const REVOKE_FORM_ID: &str = "oauth_client_revoke_form";
const DISCONNECT_FORM_ID: &str = "oauth_consent_revoke";

/// The account route of this module.
pub(crate) const ACCOUNT_ROUTES: &[AccountRoute] = &[AccountRoute {
    path: "/user/connected-apps",
    param: Param::Any,
    methods: || get(connected).post(disconnect.erased()),
}];

/// The routes of both pages.
pub fn router() -> Router<AppState> {
    let admin = Router::new()
        .route(BASE, get(list))
        .route("/admin/config/oauth/registration", post(set_registration))
        .route(
            "/admin/config/oauth/{id}/revoke",
            get(revoke_confirm).post(revoke_submit.erased()),
        )
        // Not found where the page does not exist (BG102, `admin_nav::At`).
        .layer(axum::middleware::from_fn(
            super::admin_nav::only_where_it_exists,
        ));
    super::account::serve(admin, ACCOUNT_ROUTES)
}

/// The hosts of a stored list of redirect addresses, each once.
fn hosts(redirect_uris: &serde_json::Value) -> Vec<String> {
    let mut hosts = Vec::new();
    for uri in redirect_uris
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
    {
        let host = oauth_client::redirect_host(uri);
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
}

// =============================================================================
// The clients, for an administrator
// =============================================================================

/// A client that introduced itself, as a row.
#[derive(Serialize)]
struct ClientRow {
    #[serde(flatten)]
    client: oauth_client::ClientSummary,
    hosts: Vec<String>,
}

/// A configured client, as a row.
#[derive(Serialize)]
struct ConfiguredRow {
    client_id: String,
    name: String,
    hosts: Vec<String>,
}

fn registration_form(open: bool) -> Form {
    Form::new(REGISTRATION_FORM_ID)
        .action("/admin/config/oauth/registration")
        .element(
            "open",
            FormElement::checkbox()
                .title("Let apps register themselves")
                .description(
                    "An app such as Claude or ChatGPT then needs only this site's address. It \
                     can do nothing until a person signs in here and allows it. Turning this off \
                     keeps new apps out and leaves the ones below as they are.",
                )
                .default_value(open)
                .weight(0),
        )
        .element("op", FormElement::submit("Save").weight(10))
}

/// GET /admin/config/oauth: `q` (name, client id or address contains) and `page`
/// for the clients that introduced themselves.
async fn list(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let query = ListQuery::from_params(&params);
    let like = query.like();
    let (clients, total) =
        match oauth_client::list(state.db(), like.as_deref(), PER_PAGE, query.offset()).await {
            Ok(found) => found,
            Err(e) => return failed("list the clients", &e),
        };
    let clients: Vec<ClientRow> = clients
        .into_iter()
        .map(|client| ClientRow {
            hosts: hosts(&client.redirect_uris),
            client,
        })
        .collect();
    let list = query.view(total, clients.len(), None);
    let filter = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        BASE,
        "Find an app",
        "Name, client id or address contains",
        Vec::new(),
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    // Configured clients are the install's, not one hosted site's.
    let configured: Vec<ConfiguredRow> = if crate::tenant_scope::on_site_host() {
        Vec::new()
    } else {
        match oauth_client::list_configured(state.db()).await {
            Ok(clients) => clients
                .into_iter()
                .map(|client| ConfiguredRow {
                    hosts: hosts(&client.redirect_uris),
                    client_id: client.client_id,
                    name: client.name,
                })
                .collect(),
            Err(e) => return failed("list the configured clients", &e),
        }
    };
    let form = registration_form(oauth_client::registration_open(&state).await);
    let form = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let viewer = helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("running", &state.oauth().is_some());
    context.insert("mcp_url", &oauth::resource_of(&state.base_url()));
    context.insert("clients", &clients);
    context.insert("configured", &configured);
    context.insert("list", &list);
    filter.insert_into(&mut context);
    context.insert("registration_form", &form);
    context.insert("path", BASE);
    render_admin_template(&state, &viewer, "admin/oauth-clients.html", context).await
}

/// POST /admin/config/oauth/registration
async fn set_registration(
    State(state): State<AppState>,
    session: Session,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, form_state) = match submission(&state, &session, &posted, REGISTRATION_FORM_ID).await
    {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let open = posted.contains("open");
    match web_tool::run(
        &state,
        user.id,
        OAUTH_REGISTRATION_SET,
        json!({ "open": open }),
    )
    .await
    {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            let said = if open {
                "Apps may register themselves."
            } else {
                "Apps may no longer register themselves."
            };
            flash::set(&session, flash::Level::Status, said).await;
            Redirect::to(BASE).into_response()
        }
        Err(e) => refused(&e, "The setting could not be saved."),
    }
}

/// The administrator and the checked form of a posted admin form.
async fn submission(
    state: &AppState,
    session: &Session,
    posted: &PostedForm,
    form_id: &str,
) -> Result<(User, crate::form::FormState), Response> {
    let user = require_permission(state, session, ADMINISTER).await?;
    match admin_form::check(state, session, &user, posted, form_id, Vec::new()).await {
        Ok(form_state) => Ok((user, form_state)),
        Err(Ok(errors)) => Err(admin_form::refused(&errors)),
        Err(Err(response)) => Err(response),
    }
}

fn refused(error: &ToolError, message: &str) -> Response {
    match error {
        ToolError::NotFound { .. } => render_not_found(),
        _ => {
            tracing::error!(error = %error, "an OAuth page's change failed");
            web_tool::failure(error, message)
        }
    }
}

fn failed(what: &str, error: &anyhow::Error) -> Response {
    tracing::error!(error = %error, "failed to {what}");
    render_server_error(&format!("Failed to {what}."))
}

/// GET /admin/config/oauth/{id}/revoke
async fn revoke_confirm(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let client = match oauth_client::summary(state.db(), id).await {
        Ok(Some(client)) if client.revoked.is_none() => client,
        Ok(_) => return render_not_found(),
        Err(e) => return failed("load the client", &e),
    };
    let path = format!("{BASE}/{id}/revoke");
    let viewer = helpers::user_context_for(&state, &user).await;
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, &path).await;
    let cancel = format!(
        r#"<a href="{BASE}" class="button button--secondary">{}</a>"#,
        text.html("Cancel", &[])
    );
    let form = Form::new(REVOKE_FORM_ID).action(&path).element(
        "op",
        FormElement::submit("Revoke")
            .attribute("class", "button--danger")
            .suffix(cancel)
            .weight(10),
    );
    let form = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("name", &client.name);
    context.insert("client_id", &client.client_id);
    context.insert("people", &client.people);
    context.insert("form", &form);
    context.insert("path", &path);
    render_admin_template(&state, &viewer, "admin/oauth-client-revoke.html", context).await
}

/// POST /admin/config/oauth/{id}/revoke
async fn revoke_submit(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, form_state) = match submission(&state, &session, &posted, REVOKE_FORM_ID).await {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    match web_tool::run(&state, user.id, OAUTH_CLIENT_REVOKE, json!({ "id": id })).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            flash::set(&session, flash::Level::Status, "The app was revoked.").await;
            Redirect::to(BASE).into_response()
        }
        Err(e) => refused(&e, "The app could not be revoked."),
    }
}

// =============================================================================
// The consents, for the person who gave them
// =============================================================================

/// One app the person let in.
#[derive(Serialize)]
struct ConnectedRow {
    id: Uuid,
    name: String,
    host: String,
    scope: String,
    since: String,
}

/// GET /user/connected-apps
async fn connected(State(state): State<AppState>, session: Session) -> Response {
    let user = match helpers::require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = helpers::user_context_for(&state, &user).await;
    let apps: Vec<ConnectedRow> = match oauth::consents_of(state.db(), user.id).await {
        Ok(consents) => consents
            .into_iter()
            .map(|consent| ConnectedRow {
                id: consent.id,
                host: oauth_client::redirect_host(&consent.redirect_uri),
                name: consent.name,
                scope: consent.scope,
                since: chrono::DateTime::from_timestamp(consent.changed, 0)
                    .map(super::api_token::page_time)
                    .unwrap_or_default(),
            })
            .collect(),
        Err(e) => return failed("list your apps", &e),
    };
    // One form every row's button posts, naming its row (as the admin lists do).
    let form = Form::new(DISCONNECT_FORM_ID).action(CONNECTED);
    let form = match admin_form::render_as(&state, &session, &viewer, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("apps", &apps);
    context.insert("form", &form);
    context.insert("form_id", DISCONNECT_FORM_ID);
    helpers::inject_site_context_for(&state, &session, &viewer, &mut context, CONNECTED).await;
    match state
        .theme()
        .tera()
        .render("user/connected-apps.html", &context)
    {
        Ok(html) => ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response(),
        Err(e) => failed("show your apps", &e.into()),
    }
}

/// POST /user/connected-apps
async fn disconnect(
    State(state): State<AppState>,
    session: Session,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match helpers::require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = helpers::user_context_for(&state, &user).await;
    let form_state = match admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        DISCONNECT_FORM_ID,
        vec![],
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };
    let Some(id) = posted.get("id").and_then(|id| Uuid::parse_str(id).ok()) else {
        return render_not_found();
    };
    match web_tool::run(&state, user.id, OAUTH_CONSENT_REVOKE, json!({ "id": id })).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            flash::set(&session, flash::Level::Status, "The app was disconnected.").await;
            Redirect::to(CONNECTED).into_response()
        }
        Err(e) => refused(&e, "The app could not be disconnected."),
    }
}
