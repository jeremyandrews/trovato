//! API token management routes.
//!
//! All endpoints require an authenticated session (cookie or existing Bearer token).
//!
//! `/user/tokens` is the page a person manages their own tokens on. It renders
//! the list and the create form, `user_api_token_create`, built through the
//! forms pipeline; creating and revoking go through the JSON endpoints below,
//! called by `static/js/api-tokens.js` with the page's CSRF token, so the page
//! and an API client use one contract. Without script the create form posts
//! to `POST /user/tokens`, checked through the pipeline. The raw token exists
//! only in the create response: the JSON answer, or the page answering that
//! post, which shows it once and is never cached.

use crate::routes::routing::{Erase as _, get};
use axum::http::header;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
};
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;
use uuid::Uuid;

use crate::error::AppError;
use crate::models::api_token::{ApiToken, MAX_TOKENS_PER_USER};
use crate::routes::helpers::{require_csrf_header, require_login_json};
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct CreateTokenRequest {
    pub name: String,
    /// The scopes the token carries, at least one: `content:read`,
    /// `content:write` or `full`.
    pub scopes: Vec<String>,
    /// Tool names the token may call (`item_get`, or `<owner>_*`); omitted or
    /// empty for every tool its rights allow.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Whether a write runs directly instead of becoming a proposal. Only the
    /// JSON API honours it.
    #[serde(default)]
    pub apply: bool,
    /// Days from now until the token expires, 1 to 365. Required: no token
    /// lasts forever.
    pub expires_in_days: u32,
}

#[derive(Debug, Serialize)]
pub struct CreateTokenResponse {
    pub id: Uuid,
    pub name: String,
    pub token: String,
    pub expires_at: Option<i64>,
    pub scopes: Vec<String>,
    pub tools: Vec<String>,
    pub apply: bool,
}

#[derive(Debug, Serialize)]
pub struct TokenListItem {
    pub id: Uuid,
    pub name: String,
    pub created: i64,
    pub last_used: Option<i64>,
    pub expires_at: Option<i64>,
    pub scopes: Vec<String>,
    pub tools: Vec<String>,
    pub apply: bool,
}

/// POST /api/tokens — Create a new API token.
async fn create_token(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(body): Json<CreateTokenRequest>,
) -> Result<(StatusCode, Json<CreateTokenResponse>), AppError> {
    let user_id = require_full_json(&state, &session).await?;

    // Verify CSRF token from header
    require_csrf_header(&session, &headers)
        .await
        .map_err(|_| AppError::forbidden("Invalid or missing CSRF token"))?;

    let name = body.name.trim();
    check_new_token(&state, user_id, name)
        .await?
        .map_or(Ok(()), |message| Err(AppError::bad_request(message)))?;

    let grant = grant_from(&body.scopes, &body.tools, body.apply, body.expires_in_days)
        .map_err(|e| AppError::bad_request(e.message))?;

    let (token_record, raw_token) =
        crate::services::api_token::create(&state, user_id, name, &grant)
            .await
            .map_err(|e| AppError::internal_ctx(e, "create API token"))?;

    Ok((
        StatusCode::CREATED,
        Json(CreateTokenResponse {
            id: token_record.id,
            name: token_record.name,
            token: raw_token,
            expires_at: token_record.expires_at.map(|t| t.timestamp()),
            scopes: token_record.scopes,
            tools: token_record.tools,
            apply: token_record.apply,
        }),
    ))
}

/// The signed-in user's id, provided the caller is a person at a browser or a
/// token holding `full`. Managing tokens is account management: a narrower
/// token could otherwise mint a wider one.
async fn require_full_json(state: &AppState, session: &Session) -> Result<Uuid, AppError> {
    let user = require_login_json(state, session).await?;
    match &user.credential_grant {
        Some(grant) if !grant.is_full() => Err(AppError::forbidden(
            "Managing API tokens needs a token with the `full` scope",
        )),
        _ => Ok(user.id),
    }
}

/// Why a grant cannot be issued, and which form field it concerns.
struct GrantError {
    field: &'static str,
    message: String,
}

impl GrantError {
    fn new(field: &'static str, message: String) -> Self {
        Self { field, message }
    }
}

/// The grant a create request asks for, or why it cannot be given.
///
/// Tool entries are kept as given, a blank one included: the grant check
/// rejects it, so a list that names nothing valid is an error and never the
/// unrestricted empty list.
fn grant_from(
    scopes: &[String],
    tools: &[String],
    apply: bool,
    days: u32,
) -> Result<crate::auth_scope::TokenGrant, GrantError> {
    let mut parsed = Vec::new();
    for name in scopes {
        let scope = crate::auth_scope::Scope::parse(name.trim()).ok_or_else(|| {
            GrantError::new(
                "scope",
                format!("Unknown scope `{name}`: use content:read, content:write or full."),
            )
        })?;
        if !parsed.contains(&scope) {
            parsed.push(scope);
        }
    }
    let max = u32::try_from(crate::auth_scope::MAX_TOKEN_LIFETIME_DAYS).unwrap_or(365);
    if days == 0 || days > max {
        return Err(GrantError::new(
            "expires_in_days",
            format!("A token expires in 1 to {max} days."),
        ));
    }
    let grant = crate::auth_scope::TokenGrant {
        scopes: parsed,
        tools: tools.iter().map(|t| t.trim().to_string()).collect(),
        apply,
        expires_at: Utc::now() + Duration::days(i64::from(days)),
    };
    match grant.problem(Utc::now()) {
        Some((field, message)) => Err(GrantError::new(field, message)),
        None => Ok(grant),
    }
}

/// Why a token named `name` cannot be created for `user_id`, if it cannot:
/// the name's length, or the per-user limit. Shared by the JSON endpoint and
/// the page's form.
async fn check_new_token(
    state: &AppState,
    user_id: Uuid,
    name: &str,
) -> Result<Option<String>, AppError> {
    if name.is_empty() || name.len() > 255 {
        return Ok(Some("Token name must be 1-255 characters".to_string()));
    }

    // Enforce per-user token limit
    let count = ApiToken::count_for_user(state.db(), user_id)
        .await
        .map_err(|e| AppError::internal_ctx(e, "count API tokens"))?;

    if count >= MAX_TOKENS_PER_USER {
        return Ok(Some(format!(
            "Maximum of {MAX_TOKENS_PER_USER} tokens per user"
        )));
    }
    Ok(None)
}

/// GET /api/tokens — List the current user's tokens.
async fn list_tokens(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(paging): axum::extract::Query<crate::pagination::PageParams>,
) -> Result<Json<crate::pagination::Page<TokenListItem>>, AppError> {
    let user_id = require_login_json(&state, &session).await?.id;

    let tokens = ApiToken::list_for_user(state.db(), user_id)
        .await
        .map_err(|e| AppError::internal_ctx(e, "list API tokens"))?;

    let items: Vec<TokenListItem> = tokens
        .into_iter()
        .map(|t| TokenListItem {
            id: t.id,
            name: t.name,
            created: t.created.timestamp(),
            last_used: t.last_used.map(|ts| ts.timestamp()),
            expires_at: t.expires_at.map(|ts| ts.timestamp()),
            scopes: t.scopes,
            tools: t.tools,
            apply: t.apply,
        })
        .collect();

    Ok(Json(crate::pagination::Page::slice(
        items,
        paging.window(100, 100),
    )))
}

/// DELETE /api/tokens/{id} — Revoke a token.
async fn delete_token(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let user_id = require_full_json(&state, &session).await?;

    // Verify CSRF token from header
    require_csrf_header(&session, &headers)
        .await
        .map_err(|_| AppError::forbidden("Invalid or missing CSRF token"))?;

    let deleted = crate::services::api_token::revoke(&state, id, user_id)
        .await
        .map_err(|e| AppError::internal_ctx(e, "delete API token"))?;

    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::not_found_id("token", id))
    }
}

/// One token as the page lists it, with its times already formatted.
#[derive(Debug, Serialize)]
struct TokenRow {
    id: Uuid,
    name: String,
    created: String,
    last_used: Option<String>,
    expires_at: Option<String>,
    scopes: String,
    tools: String,
    apply: bool,
}

pub(super) fn page_time(t: chrono::DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// The create form on the token page, `user_api_token_create`, showing
/// `values` (name, days) when it is shown again.
fn build_create_form(page: &TokensPage<'_>) -> crate::form::Form {
    let (name, days) = (page.name, page.days);
    let scope = if page.scope.is_empty() {
        "content:read"
    } else {
        page.scope
    };
    use crate::form::{Form, FormElement};
    Form::new("user_api_token_create")
        .action("/user/tokens")
        .element(
            "name",
            FormElement::textfield()
                .title("Name")
                .required()
                .max_length(255)
                .placeholder("e.g. Deploy script")
                .default_value(name)
                .weight(0),
        )
        .element(
            "scope",
            FormElement::radio(vec![
                ("content:read".to_string(), "Read content: view content, files and search".to_string()),
                ("content:write".to_string(), "Write content: also create, edit and delete content and comments".to_string()),
                ("full".to_string(), "Full: everything your account can do, administration included".to_string()),
            ])
            .title("What the token may do")
            .description("Your permissions limit it further. Only a full token can manage tokens and your account.")
            .default_value(scope)
            .weight(1),
        )
        .element(
            "tools",
            FormElement::textfield()
                .title("Only these tools")
                .placeholder("e.g. item_get, search_*")
                .description("Comma separated tool names, or owner_* for every tool of one owner. Leave empty for every tool the token may use.")
                .default_value(page.tools)
                .weight(2),
        )
        .element(
            "apply",
            FormElement::checkbox()
                .title("Apply writes directly")
                .description("Without this, a write over the JSON API waits as a proposal a person applies. It never applies over MCP.")
                .default_value(page.apply)
                .weight(3),
        )
        .element(
            "expires_in_days",
            FormElement::input("number")
                .title("Expires after (days)")
                .required()
                .attribute("min", "1")
                .attribute("max", "365")
                .default_value(if days.is_empty() { "90" } else { days })
                .weight(4),
        )
        .element("op", FormElement::submit("Create token").weight(100))
}

/// GET /user/tokens — the signed-in user's API tokens, and the forms to create
/// and revoke them.
async fn tokens_page(State(state): State<AppState>, session: Session) -> Response {
    let user = match crate::routes::helpers::require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    render_tokens_page(&state, &session, &user, TokensPage::default()).await
}

/// What the token page shows besides the list: the create form's values
/// and errors, or the token just created.
#[derive(Default)]
struct TokensPage<'a> {
    name: &'a str,
    days: &'a str,
    scope: &'a str,
    tools: &'a str,
    apply: bool,
    errors: Vec<crate::form::ValidationError>,
    created: Option<String>,
}

/// Render the token page for `user`.
async fn render_tokens_page(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    page: TokensPage<'_>,
) -> Response {
    let csrf_token = crate::form::csrf::generate_csrf_token(session).await;
    let tokens = match ApiToken::list_for_user(state.db(), user.id).await {
        Ok(tokens) => tokens,
        Err(e) => {
            tracing::error!(error = %e, "failed to list API tokens for the token page");
            return crate::routes::helpers::render_server_error("Could not load your API tokens.");
        }
    };
    let rows: Vec<TokenRow> = tokens
        .into_iter()
        .map(|t| TokenRow {
            id: t.id,
            name: t.name,
            created: page_time(t.created),
            last_used: t.last_used.map(page_time),
            expires_at: t.expires_at.map(page_time),
            scopes: t.scopes.join(", "),
            tools: t.tools.join(", "),
            apply: t.apply,
        })
        .collect();

    let mut context = tera::Context::new();
    if rows.len() < MAX_TOKENS_PER_USER as usize {
        let viewer = crate::routes::helpers::user_context_for(state, user).await;
        match super::admin_form::render_as(
            state,
            session,
            &viewer,
            build_create_form(&page),
            &page.errors,
        )
        .await
        {
            Ok(html) => context.insert("create_form", &html),
            Err(refusal) => return refusal,
        }
    }
    context.insert("csrf_token", &csrf_token);
    context.insert("user", user);
    context.insert("tokens", &rows);
    context.insert("max_tokens", &MAX_TOKENS_PER_USER);
    if let Some(created) = &page.created {
        context.insert("created_token", created);
    }
    crate::routes::helpers::inject_site_context(state, session, &mut context, "/user/tokens").await;

    let status = if page.errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    match state.theme().tera().render("user/tokens.html", &context) {
        // A page holding a raw token must not be kept by any cache.
        Ok(html) => (status, [(header::CACHE_CONTROL, "no-store")], Html(html)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the token page");
            crate::routes::helpers::render_server_error("Could not render the token page.")
        }
    }
}

/// POST /user/tokens — the create form, posted without script.
///
/// Checked through the forms pipeline, then the same checks as the JSON
/// endpoint; the page that answers shows the new token once.
async fn create_token_form(
    State(state): State<AppState>,
    session: Session,
    axum::Form(pairs): axum::Form<Vec<(String, String)>>,
) -> Response {
    let posted = crate::content::submission::PostedForm(pairs);
    let user = match crate::routes::helpers::require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let name = posted.get("name").unwrap_or_default().trim();
    let days = posted.get("expires_in_days").unwrap_or_default().trim();
    let mut errors = Vec::new();
    match check_new_token(&state, user.id, name).await {
        Ok(Some(message)) => errors.push(crate::form::ValidationError::form(message)),
        Ok(None) => {}
        Err(e) => return e.into_response(),
    }
    let scope = posted.get("scope").unwrap_or_default().trim();
    let tools = posted.get("tools").unwrap_or_default().trim();
    let apply = posted.contains("apply") && posted.get("apply") != Some("0");
    // Nothing typed is no allowlist; anything typed is a list whose entries
    // must all be names, so `,` or ` , ` is an error, not "every tool".
    let tool_list: Vec<String> = if tools.is_empty() {
        Vec::new()
    } else {
        tools.split(',').map(|t| t.trim().to_string()).collect()
    };
    let grant = match days.parse::<u32>() {
        Ok(days) => grant_from(&[scope.to_string()], &tool_list, apply, days),
        Err(_) => Err(GrantError::new(
            "expires_in_days",
            "Expires after must be a whole number of days from 1 to 365.".to_string(),
        )),
    };
    let grant = match grant {
        Ok(grant) => Some(grant),
        Err(GrantError { field, message }) => {
            errors.push(crate::form::ValidationError::field(field, message));
            None
        }
    };
    let viewer = crate::routes::helpers::user_context_for(&state, &user).await;
    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        "user_api_token_create",
        errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => {
            let page = TokensPage {
                name,
                days,
                scope,
                tools,
                apply,
                errors,
                created: None,
            };
            return render_tokens_page(&state, &session, &user, page).await;
        }
    };

    let Some(grant) = grant else {
        return AppError::internal_ctx(anyhow::anyhow!("no grant"), "create API token")
            .into_response();
    };
    let raw_token = match crate::services::api_token::create(&state, user.id, name, &grant).await {
        Ok((_, raw_token)) => raw_token,
        Err(e) => return AppError::internal_ctx(e, "create API token").into_response(),
    };
    state
        .forms()
        .submitted(
            &form_state,
            &posted,
            None,
            &super::item_form::tap_state(&state, &viewer),
        )
        .await;
    let page = TokensPage {
        created: Some(raw_token),
        ..Default::default()
    };
    render_tokens_page(&state, &session, &user, page).await
}

/// The routes this module serves under `/user` (`super::account`).
pub(crate) const ACCOUNT_ROUTES: &[super::account::AccountRoute] =
    &[super::account::AccountRoute {
        path: "/user/tokens",
        param: super::account::Param::Any,
        methods: || get(tokens_page).post(create_token_form.erased()),
    }];

pub fn router() -> Router<AppState> {
    super::account::serve(Router::new(), ACCOUNT_ROUTES)
}

/// The API token JSON API, under `/api/v1` ([`super::api`]).
pub fn api() -> super::api::ApiRoutes {
    use super::api::doc;
    super::api::ApiRoutes::new("tokens")
        .post(
            "/tokens",
            create_token,
            doc("Create an API token for the caller (`X-CSRF-Token`)"),
        )
        .get(
            "/tokens",
            list_tokens,
            doc("List the caller's API tokens").paged(100, 100),
        )
        .delete(
            "/tokens/{id}",
            delete_token,
            doc("Revoke one of the caller's API tokens (`X-CSRF-Token`)"),
        )
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_error_names_its_field_whatever_the_wording() {
        let tools = |list: &[&str]| {
            let list: Vec<String> = list.iter().map(|s| (*s).to_string()).collect();
            grant_from(&["content:read".to_string()], &list, false, 30)
        };
        // A tool name that mentions other fields stays a `tools` error.
        let err = tools(&["scope expires"]).err().unwrap();
        assert_eq!(err.field, "tools");
        let err = tools(&["item_get", ""]).err().unwrap();
        assert_eq!(err.field, "tools");
        let err = grant_from(&["nope".to_string()], &[], false, 30)
            .err()
            .unwrap();
        assert_eq!(err.field, "scope");
        let err = grant_from(&["full".to_string()], &[], false, 400)
            .err()
            .unwrap();
        assert_eq!(err.field, "expires_in_days");
        assert!(tools(&[]).is_ok());
    }
}
