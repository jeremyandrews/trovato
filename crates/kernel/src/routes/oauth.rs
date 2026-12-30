//! The authorization server's endpoints (B419g).
//!
//! | Path | For |
//! |---|---|
//! | `/.well-known/oauth-protected-resource` (and `/mcp` under it) | the resource and who authorizes for it (RFC 9728) |
//! | `/.well-known/oauth-authorization-server` | the endpoints and what they support (RFC 8414) |
//! | `/oauth/register` | a client introduces itself (RFC 7591) |
//! | `/oauth/authorize` | the person signs in, sees who asks for what, and decides |
//! | `/oauth/token` | code and refresh token for tokens |
//! | `/oauth/revoke` | a client gives its tokens up (RFC 7009) |
//!
//! All but `/oauth/authorize` are called by programs: they read no cookie and no
//! bearer token, so there is nothing of a person's for another site to abuse, and
//! they answer errors in the JSON of RFC 6749. `/oauth/authorize` is the
//! opposite: only a person in a browser session may use it, and a request
//! carrying a token is refused before it gets here (`middleware::api_token`).

use std::collections::HashMap;

use crate::routes::routing::{Erase as _, get, post};
use axum::body::Bytes;
use axum::extract::rejection::FormRejection;
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::{Form as Posted, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tower_sessions::Session;

use super::{admin_form, helpers};
use crate::auth_scope::Scope;
use crate::content::submission::PostedForm;
use crate::form::{Form, FormElement, ValidationError};
use crate::middleware::ClientIp;
use crate::models::User;
use crate::services::oauth::{self, CodeExchange, OAuthError, SCOPES};
use crate::services::oauth_client::{self, Asking, Client, ClientKind, RegistrationRequest};
use crate::state::AppState;

/// Where the resource's metadata is, and where a client that derives the address
/// from the resource's own path looks for it (RFC 9728 section 3.1).
const RESOURCE_METADATA: &str = "/.well-known/oauth-protected-resource";
const RESOURCE_METADATA_AT_PATH: &str = "/.well-known/oauth-protected-resource/mcp";
/// Where the authorization server's metadata is.
const SERVER_METADATA: &str = "/.well-known/oauth-authorization-server";

/// The consent form.
const CONSENT_FORM_ID: &str = "oauth_consent";
/// The key the request waits under, in the consent form's saved state.
const REQUEST_KEY: &str = "authorization_request";

/// How many clients one address may register in an hour.
const REGISTRATIONS_PER_HOUR: u32 = 20;
/// The largest registration read.
const MAX_REGISTRATION_BYTES: usize = 64 * 1024;
/// The longest `state` carried for a client.
const MAX_STATE_LENGTH: usize = 2048;

/// The authorization server's routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(RESOURCE_METADATA, get(resource_metadata))
        .route(RESOURCE_METADATA_AT_PATH, get(resource_metadata))
        .route(SERVER_METADATA, get(server_metadata))
        .route("/oauth/register", post(register))
        .route("/oauth/authorize", get(authorize).post(decide.erased()))
        .route("/oauth/token", post(token))
        .route("/oauth/revoke", post(revoke))
}

/// Whether `path` is an endpoint a program calls, where no bearer token
/// identifies anyone.
pub(crate) fn is_client_endpoint(path: &str) -> bool {
    matches!(
        path.trim_end_matches('/'),
        "/oauth/register"
            | "/oauth/token"
            | "/oauth/revoke"
            | RESOURCE_METADATA
            | RESOURCE_METADATA_AT_PATH
            | SERVER_METADATA
    )
}

/// The space separated names of every scope.
fn all_scopes() -> String {
    SCOPES.map(Scope::as_str).join(" ")
}

/// The `WWW-Authenticate` of a 401: `Bearer`, and where OAuth is on, where to
/// find out how to be authorized (RFC 9728 section 5.1). `presented` when the
/// request did carry a token.
pub(crate) fn challenge(state: &AppState, presented: bool) -> HeaderValue {
    let bare = HeaderValue::from_static("Bearer");
    if state.oauth().is_none() {
        return bare;
    }
    let mut value = format!(
        r#"Bearer resource_metadata="{}{RESOURCE_METADATA}", scope="{}""#,
        state.base_url(),
        all_scopes()
    );
    if presented {
        value.push_str(r#", error="invalid_token""#);
    }
    HeaderValue::from_str(&value).unwrap_or(bare)
}

// =============================================================================
// Metadata
// =============================================================================

/// A document that says how things are now: a setting may change it.
fn document(body: serde_json::Value) -> Response {
    ([(header::CACHE_CONTROL, "no-cache")], Json(body)).into_response()
}

/// GET /.well-known/oauth-protected-resource
async fn resource_metadata(State(state): State<AppState>) -> Response {
    if state.oauth().is_none() || !crate::mcp::enabled(&state).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let base_url = state.base_url();
    document(json!({
        "resource": oauth::resource_of(&base_url),
        "authorization_servers": [base_url],
        "scopes_supported": SCOPES.map(Scope::as_str),
        "bearer_methods_supported": ["header"],
    }))
}

/// GET /.well-known/oauth-authorization-server
async fn server_metadata(State(state): State<AppState>) -> Response {
    if state.oauth().is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let base_url = state.base_url();
    let open = oauth_client::registration_open(&state).await;
    let mut body = json!({
        "issuer": base_url,
        "authorization_endpoint": format!("{base_url}/oauth/authorize"),
        "token_endpoint": format!("{base_url}/oauth/token"),
        "revocation_endpoint": format!("{base_url}/oauth/revoke"),
        "scopes_supported": SCOPES.map(Scope::as_str),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
        "revocation_endpoint_auth_methods_supported": ["none", "client_secret_post"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true,
        "client_id_metadata_document_supported": open,
    });
    if open {
        body["registration_endpoint"] = json!(format!("{base_url}/oauth/register"));
    }
    document(body)
}

// =============================================================================
// What a program is answered
// =============================================================================

fn not_running() -> Response {
    crate::error::AppError::with_status(StatusCode::SERVICE_UNAVAILABLE, "OAuth not enabled")
        .into_response()
}

/// An answer no cache may keep (RFC 6749 section 5.1).
fn uncached(status: StatusCode, body: impl Serialize) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        Json(body),
    )
        .into_response()
}

/// The one JSON error body of the kernel's that is not an `AppError`: RFC 6749
/// section 5.2 and RFC 7591 section 3.2.2 fix its fields, and clients act on
/// `error`.
#[derive(Serialize)]
struct ProtocolError<'a> {
    error: &'a str,
    error_description: &'a str,
}

fn error_body<'a>(error: &'a str, error_description: &'a str) -> ProtocolError<'a> {
    ProtocolError {
        error,
        error_description,
    }
}

fn refused(error: &OAuthError) -> Response {
    let status = match error {
        OAuthError::InvalidClient => StatusCode::UNAUTHORIZED,
        OAuthError::Internal(e) => {
            tracing::error!(error = %e, "an OAuth request failed");
            StatusCode::INTERNAL_SERVER_ERROR
        }
        _ => StatusCode::BAD_REQUEST,
    };
    uncached(status, error_body(error.code(), &error.to_string()))
}

// =============================================================================
// Registration
// =============================================================================

/// POST /oauth/register
async fn register(
    State(state): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    body: Bytes,
) -> Response {
    if state.oauth().is_none() || !oauth_client::registration_open(&state).await {
        return uncached(
            StatusCode::FORBIDDEN,
            error_body(
                "access_denied",
                "This site does not let clients register themselves",
            ),
        );
    }
    let who = format!("{}:{}", crate::tenant_scope::write_tenant(), ip.0);
    if let Err(retry_after) = state
        .rate_limiter()
        .check_limit(
            "oauth_register",
            &who,
            REGISTRATIONS_PER_HOUR,
            std::time::Duration::from_secs(3600),
        )
        .await
    {
        let mut response = uncached(
            StatusCode::TOO_MANY_REQUESTS,
            error_body("temporarily_unavailable", "Too many registrations"),
        );
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(retry_after));
        return response;
    }
    let request = (body.len() <= MAX_REGISTRATION_BYTES)
        .then(|| serde_json::from_slice::<RegistrationRequest>(&body).ok())
        .flatten();
    let Some(request) = request else {
        return uncached(
            StatusCode::BAD_REQUEST,
            error_body(
                "invalid_client_metadata",
                "The body must be a JSON object describing the client",
            ),
        );
    };
    match oauth_client::register(state.db(), request).await {
        Ok(Some(client)) => uncached(
            StatusCode::CREATED,
            json!({
                "client_id": client.client_id,
                "client_id_issued_at": chrono::Utc::now().timestamp(),
                "client_name": client.name,
                "redirect_uris": client.redirect_uris,
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
                "scope": all_scopes(),
            }),
        ),
        Ok(None) => uncached(
            StatusCode::BAD_REQUEST,
            error_body(
                "invalid_redirect_uri",
                "At least one redirect_uris entry must be https, or http on a loopback address, \
                 with no fragment and no user",
            ),
        ),
        Err(e) => refused(&OAuthError::Internal(e)),
    }
}

// =============================================================================
// Authorization
// =============================================================================

/// What a client asked for, checked: everything a decision needs. It waits in
/// the consent form's saved state on the server, so what the person answers is
/// what was checked, whatever the browser sends back.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuthorizationRequest {
    client_id: String,
    /// Where the answer goes.
    redirect_uri: String,
    /// The widest scope asked for.
    requested: Scope,
    state: Option<String>,
    code_challenge: String,
}

impl AuthorizationRequest {
    /// The scopes the person may choose from.
    fn offered(&self, client: &Client) -> Vec<Scope> {
        SCOPES
            .into_iter()
            .filter(|scope| *scope <= self.requested && client.may_hold(*scope))
            .collect()
    }
}

/// The redirect that answers a client: `parameters`, its `state` and this site's
/// issuer (RFC 9207) added to `redirect_uri`.
///
/// `303`, so that a browser that posted the consent form gets the client's page
/// and never posts the form's fields to it.
fn answer(
    state: &AppState,
    redirect_uri: &str,
    client_state: Option<&str>,
    parameters: &[(&str, &str)],
) -> Response {
    let base_url = state.base_url();
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.extend_pairs(parameters);
    if let Some(client_state) = client_state {
        query.append_pair("state", client_state);
    }
    query.append_pair("iss", &base_url);
    // Appended to the address as registered, not to a parsed and rewritten one.
    let separator = match redirect_uri.split_once('?') {
        None => "?",
        Some((_, "")) => "",
        Some(_) => "&",
    };
    let location = format!("{redirect_uri}{separator}{}", query.finish());
    match HeaderValue::from_str(&location) {
        Ok(location) => (
            StatusCode::SEE_OTHER,
            [
                (header::LOCATION, location),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                (
                    header::REFERRER_POLICY,
                    HeaderValue::from_static("no-referrer"),
                ),
            ],
        )
            .into_response(),
        Err(_) => helpers::render_error("The app's address is not valid."),
    }
}

/// Why a request cannot be put to the person, in RFC 6749's word and in one a
/// person can read.
struct Problem {
    code: &'static str,
    message: &'static str,
}

/// Check what a client asked for beyond who it is and where the answer goes.
fn checked(
    base_url: &str,
    client: &Client,
    redirect_uri: &str,
    parameters: &HashMap<String, String>,
) -> Result<AuthorizationRequest, Problem> {
    let get = |name: &str| {
        parameters
            .get(name)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    };
    let problem = |code, message| Err(Problem { code, message });
    if get("response_type") != Some("code") {
        return problem(
            "unsupported_response_type",
            "The app asked for something other than a code.",
        );
    }
    if !client.supports_grant("authorization_code") {
        return problem("unauthorized_client", "The app may not ask for a code.");
    }
    // An absent method means `plain` (RFC 7636), so it must be there.
    let Some(code_challenge) = get("code_challenge")
        .filter(|c| get("code_challenge_method") == Some("S256") && oauth::is_challenge(c))
    else {
        return problem(
            "invalid_request",
            "The app did not protect its request with PKCE and S256, which this site requires.",
        );
    };
    if oauth::check_resource(base_url, get("resource")).is_err() {
        return problem(
            "invalid_target",
            "The app asked for access to a resource that is not this site's.",
        );
    }
    let state = get("state");
    if state.is_some_and(|s| s.len() > MAX_STATE_LENGTH) {
        return problem("invalid_request", "The app's request is too long.");
    }
    let request = AuthorizationRequest {
        client_id: client.client_id.clone(),
        redirect_uri: redirect_uri.to_string(),
        // A client that names no scope the site has gets the narrowest.
        requested: get("scope")
            .and_then(oauth::widest_scope)
            .unwrap_or(Scope::ContentRead),
        state: state.map(str::to_string),
        code_challenge: code_challenge.to_string(),
    };
    if request.offered(client).is_empty() {
        return problem("invalid_scope", "The app may not hold what it asked for.");
    }
    Ok(request)
}

/// GET /oauth/authorize
async fn authorize(
    State(state): State<AppState>,
    session: Session,
    Query(parameters): Query<HashMap<String, String>>,
) -> Response {
    if state.oauth().is_none() {
        return not_running();
    }
    // The person first: an unknown caller learns nothing about clients, and
    // cannot make the site fetch a metadata document.
    let user = match helpers::require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let client_id = parameters.get("client_id").map_or("", String::as_str);
    let client = match oauth_client::find_or_fetch(&state, user.id, client_id).await {
        Ok(Asking::Known(client)) => client,
        Ok(Asking::TooMany) => {
            return helpers::error_page(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many apps asked in the last hour. Try again later.",
            );
        }
        Ok(Asking::Nobody) => {
            return helpers::render_error(
                "This site does not know the app that sent you here, or no longer lets it in.",
            );
        }
        Err(e) => return failed(&e),
    };
    let asked = parameters
        .get("redirect_uri")
        .map(String::as_str)
        .filter(|uri| !uri.is_empty());
    // Until the address is known to be the client's, nothing is sent to it.
    let Some(redirect_uri) = client.redirect_for(asked) else {
        return helpers::render_error(
            "The app asked for the answer to be sent to an address it did not register.",
        );
    };
    let consent = match oauth::consent_of(state.db(), user.id, &client.client_id).await {
        Ok(consent) => consent.filter(|c| c.redirect_uri == redirect_uri),
        Err(e) => return failed(&e),
    };
    let request = match checked(&state.base_url(), &client, &redirect_uri, &parameters) {
        Ok(request) => request,
        // Anyone can register a client with any https address, so sending every
        // mistake there would turn the site into an open redirector. Only an
        // address an administrator or this person has already accepted gets one.
        Err(problem) if client.kind == ClientKind::Configured || consent.is_some() => {
            return answer(
                &state,
                &redirect_uri,
                parameters.get("state").map(String::as_str),
                &[
                    ("error", problem.code),
                    ("error_description", problem.message),
                ],
            );
        }
        Err(problem) => return helpers::render_error(problem.message),
    };

    // The person has answered this question before. A loopback address is not
    // remembered: any program on the machine can listen there and send the
    // client's own public id (RFC 8252 section 8.6).
    let ask_again = parameters
        .get("prompt")
        .is_some_and(|p| p.split_whitespace().any(|word| word == "consent"));
    if let Some(consent) = consent
        && !ask_again
        && !oauth_client::redirect_is_loopback(&redirect_uri)
        && let Some(given) = Scope::parse(&consent.scope)
        && Scope::parse(&consent.requested).is_some_and(|before| request.requested <= before)
    {
        let scope = given.min(request.requested);
        if client.may_hold(scope) {
            return send_code(&state, &user, &request, consent.id, scope).await;
        }
    }
    show_consent(&state, &session, &user, &client, &request, None).await
}

fn failed(error: &anyhow::Error) -> Response {
    tracing::error!(error = %error, "an authorization request failed");
    helpers::render_server_error("The app's request could not be handled.")
}

/// Answer the client with a code for `scope` under `consent`.
async fn send_code(
    state: &AppState,
    user: &User,
    request: &AuthorizationRequest,
    consent: uuid::Uuid,
    scope: Scope,
) -> Response {
    let code = oauth::issue_code(
        state,
        consent,
        user.id,
        &request.client_id,
        scope,
        &request.redirect_uri,
        &request.code_challenge,
    )
    .await;
    match code {
        Ok(code) => answer(
            state,
            &request.redirect_uri,
            request.state.as_deref(),
            &[("code", &code)],
        ),
        Err(e) => failed(&e),
    }
}

/// What a person reads for a scope.
fn scope_label(scope: Scope) -> &'static str {
    match scope {
        Scope::ContentRead => "Read: see and search the content you can see (content:read)",
        Scope::ContentWrite => {
            "Read and write: also propose new content, edits and deletions (content:write)"
        }
        Scope::Full => "Everything your account can do, administration included (full)",
    }
}

/// The form: which of the scopes asked for to give, and yes or no.
fn consent_form(offered: &[Scope], chosen: Option<Scope>) -> Form {
    let options = offered
        .iter()
        .map(|scope| (scope.as_str().to_string(), scope_label(*scope).to_string()))
        .collect();
    // Whatever was asked for, the narrowest is what a person gives by only
    // pressing the button. After a mistake, what they chose stays chosen.
    let selected = chosen
        .or(offered.first().copied())
        .map_or("", Scope::as_str);
    let mut form = Form::new(CONSENT_FORM_ID)
        .action("/oauth/authorize")
        .element(
            "scope",
            FormElement::radio(options)
                .title("What may it do?")
                .default_value(selected)
                .required()
                .weight(0),
        );
    if offered.contains(&Scope::Full) {
        form = form.element(
            "confirm_full",
            FormElement::checkbox()
                .title("Yes, let it do everything my account can do")
                .description("Needed only when you choose everything.")
                .weight(1),
        );
    }
    form.element("allow", FormElement::submit("Allow").weight(10))
        .element(
            "deny",
            FormElement::submit("Do not allow")
                .attribute("class", "button--secondary")
                .weight(11),
        )
}

/// The consent screen.
async fn show_consent(
    state: &AppState,
    session: &Session,
    user: &User,
    client: &Client,
    request: &AuthorizationRequest,
    mistake: Option<(Option<Scope>, ValidationError)>,
) -> Response {
    let (chosen, errors) = match mistake {
        Some((chosen, error)) => (chosen, vec![error]),
        None => (None, Vec::new()),
    };
    let viewer = helpers::user_context_for(state, user).await;
    let saved = match serde_json::to_value(request) {
        Ok(value) => HashMap::from([(REQUEST_KEY.to_string(), value)]),
        Err(e) => return failed(&e.into()),
    };
    let form = consent_form(&request.offered(client), chosen);
    let form = match admin_form::build_with(state, session, &viewer, form, saved).await {
        Ok(form) => form,
        Err(response) => return response,
    };
    let form = match state.theme().render_form_with_errors(&form, &errors) {
        Ok(html) => html,
        Err(e) => return failed(&e),
    };
    let mut context = tera::Context::new();
    context.insert("form", &form);
    context.insert("client_name", &client.name);
    context.insert("client_kind", &client.kind);
    context.insert("client_id", &client.client_id);
    context.insert(
        "redirect_host",
        &oauth_client::redirect_host(&request.redirect_uri),
    );
    context.insert(
        "loopback",
        &oauth_client::redirect_is_loopback(&request.redirect_uri),
    );
    context.insert("account_name", &user.name);
    helpers::inject_site_context_for(state, session, &viewer, &mut context, "/oauth/authorize")
        .await;
    match state
        .theme()
        .tera()
        .render("user/oauth-consent.html", &context)
    {
        Ok(html) => {
            let mut response = ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response();
            // The answer to this form is a redirect to the client, which a
            // browser holds to `form-action` too: this page alone may post
            // to, or be sent on to, the client's checked address (B364).
            if let Some(origin) =
                crate::middleware::security_headers::FormActionOrigin::for_redirect(
                    &request.redirect_uri,
                )
            {
                response.extensions_mut().insert(origin);
            }
            response
        }
        Err(e) => failed(&e.into()),
    }
}

/// POST /oauth/authorize: the person's answer.
///
/// The one state changing handler here that is not a tool, on purpose: a tool is
/// what a token can call, and letting a program in is what no token may do
/// (`tools::surface_allowlist`).
async fn decide(
    State(state): State<AppState>,
    session: Session,
    Posted(pairs): Posted<Vec<(String, String)>>,
) -> Response {
    if state.oauth().is_none() {
        return not_running();
    }
    let user = match helpers::require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let posted = PostedForm(pairs);
    let viewer = helpers::user_context_for(&state, &user).await;
    // The CSRF token, and that this person was shown this very form.
    let form_state =
        match admin_form::check_as(&state, &session, &viewer, &posted, CONSENT_FORM_ID, vec![])
            .await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    let Some(request) = form_state
        .extra
        .get(REQUEST_KEY)
        .and_then(|value| AuthorizationRequest::deserialize(value).ok())
    else {
        return helpers::render_error("The form has expired. Reload the page and try again.");
    };
    // The client may have been revoked, or changed its addresses, while the
    // screen was open.
    let client = match oauth_client::find(state.db(), &request.client_id).await {
        Ok(client) => client.filter(|c| c.redirect_for(Some(&request.redirect_uri)).is_some()),
        Err(e) => return failed(&e),
    };
    let Some(client) = client else {
        return helpers::render_error(
            "This site does not know the app that sent you here, or no longer lets it in.",
        );
    };
    if posted.contains("deny") {
        return answer(
            &state,
            &request.redirect_uri,
            request.state.as_deref(),
            &[("error", "access_denied")],
        );
    }
    let offered = request.offered(&client);
    let chosen = posted
        .get("scope")
        .and_then(Scope::parse)
        .filter(|scope| offered.contains(scope));
    let problem = match chosen {
        _ if !posted.contains("allow") => Some(("scope", "Choose Allow or Do not allow.")),
        None => Some(("scope", "Choose one of the options.")),
        Some(Scope::Full) if !posted.contains("confirm_full") => Some((
            "confirm_full",
            "Tick the box to let the app do everything your account can do, or choose less.",
        )),
        Some(_) => None,
    };
    let (Some(scope), None) = (chosen, problem) else {
        let mistake =
            problem.map(|(field, message)| (chosen, ValidationError::field(field, message)));
        return show_consent(&state, &session, &user, &client, &request, mistake).await;
    };
    let consent = match oauth::give_consent(
        &state,
        user.id,
        &client.client_id,
        scope,
        request.requested,
        &request.redirect_uri,
    )
    .await
    {
        Ok(consent) => consent,
        Err(e) => return failed(&e),
    };
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    send_code(&state, &user, &request, consent, scope).await
}

// =============================================================================
// Tokens
// =============================================================================

/// What a client sends to `/oauth/token` and `/oauth/revoke`.
#[derive(Deserialize)]
struct TokenRequest {
    #[serde(default)]
    grant_type: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    code: String,
    redirect_uri: Option<String>,
    #[serde(default)]
    code_verifier: String,
    #[serde(default)]
    refresh_token: String,
    resource: Option<String>,
}

/// POST /oauth/token
async fn token(
    State(state): State<AppState>,
    body: Result<Posted<TokenRequest>, FormRejection>,
) -> Response {
    let Ok(Posted(ask)) = body else {
        return refused(&OAuthError::InvalidRequest(
            "the body must be a form (application/x-www-form-urlencoded)",
        ));
    };
    let Some(oauth) = state.oauth() else {
        return not_running();
    };
    let answered = match ask.grant_type.as_str() {
        "authorization_code" => {
            oauth::exchange_code(
                &state,
                oauth,
                CodeExchange {
                    code: &ask.code,
                    client_id: &ask.client_id,
                    client_secret: &ask.client_secret,
                    redirect_uri: ask.redirect_uri.as_deref(),
                    code_verifier: &ask.code_verifier,
                    resource: ask.resource.as_deref(),
                },
            )
            .await
        }
        "refresh_token" => {
            oauth::refresh(
                &state,
                oauth,
                &ask.refresh_token,
                &ask.client_id,
                &ask.client_secret,
                ask.resource.as_deref(),
            )
            .await
        }
        "" => Err(OAuthError::InvalidRequest("grant_type is required")),
        _ => {
            return uncached(
                StatusCode::BAD_REQUEST,
                error_body(
                    "unsupported_grant_type",
                    "The grant types are authorization_code and refresh_token",
                ),
            );
        }
    };
    match answered {
        Ok(tokens) => uncached(StatusCode::OK, tokens),
        Err(e) => refused(&e),
    }
}

/// What a client sends to give a token up.
#[derive(Deserialize)]
struct RevokeRequest {
    #[serde(default)]
    token: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
}

/// POST /oauth/revoke
async fn revoke(
    State(state): State<AppState>,
    body: Result<Posted<RevokeRequest>, FormRejection>,
) -> Response {
    let Ok(Posted(ask)) = body else {
        return refused(&OAuthError::InvalidRequest(
            "the body must be a form (application/x-www-form-urlencoded)",
        ));
    };
    let Some(oauth) = state.oauth() else {
        return not_running();
    };
    match oauth::revoke(
        &state,
        oauth,
        &ask.token,
        &ask.client_id,
        &ask.client_secret,
    )
    .await
    {
        Ok(()) => uncached(StatusCode::OK, json!({})),
        Err(e) => refused(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_call_every_endpoint_but_the_person_s() {
        for path in [
            "/oauth/token",
            "/oauth/revoke",
            "/oauth/register",
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-authorization-server",
        ] {
            assert!(is_client_endpoint(path), "{path}");
        }
        for path in ["/oauth/authorize", "/oauth", "/oauth/token/x", "/mcp", "/"] {
            assert!(!is_client_endpoint(path), "{path}");
        }
    }

    #[test]
    fn full_is_offered_last_and_asks_twice() {
        let form = consent_form(&SCOPES, None);
        assert_eq!(
            form.elements["scope"].default_value,
            Some(json!("content:read"))
        );
        assert!(form.elements.contains_key("confirm_full"));
        let narrow = consent_form(&[Scope::ContentRead, Scope::ContentWrite], None);
        assert!(!narrow.elements.contains_key("confirm_full"));
    }
}
