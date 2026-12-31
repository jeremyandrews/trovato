//! Account holder forms for linking and removing external identities.
use super::external_login::{PREFIX, begin, buttons, failure};
use crate::external_identity::Provider;
use crate::routes::{admin_form, helpers};
use crate::services::account_proof::{self, Purpose};
use crate::{
    content::submission::PostedForm,
    form::{Form, FormElement},
    middleware::ClientIp,
    state::AppState,
    tenant_scope::write_tenant,
};
use anyhow::{Result, ensure};
use axum::{
    Extension,
    extract::{Form as Posted, State},
    response::{Html, IntoResponse, Redirect, Response},
};
use tower_sessions::Session;
use uuid::Uuid;

const PATH: &str = "/user/linked-accounts";

pub(super) async fn page(State(state): State<AppState>, session: Session) -> Response {
    let Some(user) = helpers::session_user(&state, &session).await else {
        return Redirect::to("/user/login?destination=/user/linked-accounts").into_response();
    };
    render(&state, &session, &user, &[]).await
}

/// The id of the form that does `action`. An account form (`user_`), so that
/// a plugin's alteration of it is discarded and no form tap, AJAX trigger
/// included, hears the password or code the link form asks for.
fn form_id(action: &str) -> String {
    format!("user_external_{action}")
}

/// The page for `user`, with `link_errors` on the form that links a provider.
///
/// Linking asks for the proof the account gives (`services::account_proof`,
/// B674): a provider linked from an open session alone would give whoever
/// holds it a fresh sign in of their own.
async fn render(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    link_errors: &[crate::form::ValidationError],
) -> Response {
    let viewer = helpers::user_context_for(state, user).await;
    let Ok(providers) = buttons(state).await else {
        return helpers::render_server_error("Unable to load providers.");
    };
    let Ok(links) = sqlx::query_as::<_, (Uuid, String, String)>(
        "SELECT id, provider, subject FROM external_identity
         WHERE user_id = $1 AND tenant_id = $2 ORDER BY provider, subject",
    )
    .bind(user.id)
    .bind(write_tenant())
    .fetch_all(state.db())
    .await
    else {
        return helpers::render_server_error("Unable to load linked accounts.");
    };
    let Ok(proofs) = account_proof::accepted_for(state, user.id).await else {
        return helpers::render_server_error("Unable to load linked accounts.");
    };
    let proofs = proofs.unwrap_or_default();
    let recent = account_proof::signed_in_recently(session).await;
    let mut ctx = tera::Context::new();
    ctx.insert("links", &links);
    let add = providers
        .into_iter()
        .map(|b| (b.key, b.text))
        .collect::<Vec<_>>();
    let remove = links
        .iter()
        .map(|(id, key, sub)| (id.to_string(), format!("{key} ({sub})")))
        .collect::<Vec<_>>();
    for (action, title, options) in [
        ("link", "Link provider", add),
        ("unlink", "Unlink account", remove),
    ] {
        if options.is_empty() {
            continue;
        }
        let mut form = Form::new(form_id(action))
            .action(PATH)
            .element("action", FormElement::hidden().default_value(action))
            .element(
                "choice",
                FormElement::select(options).title(title).required(),
            );
        let mut errors: &[crate::form::ValidationError] = &[];
        if action == "link" {
            form = account_proof::form_fields(form, &proofs, Purpose::LinkProvider, recent);
            errors = link_errors;
        }
        let form = form.element("op", FormElement::submit(title).weight(100));
        match admin_form::render_as(state, session, &viewer, form, errors).await {
            Ok(html) => ctx.insert(action, &html),
            Err(response) => return response,
        }
    }
    helpers::inject_site_context_for(state, session, &viewer, &mut ctx, PATH).await;
    match state
        .theme()
        .tera()
        .render("user/linked-accounts.html", &ctx)
    {
        Ok(html) => Html(html).into_response(),
        Err(_) => helpers::render_server_error("Unable to display linked accounts."),
    }
}

pub(super) async fn change(
    State(state): State<AppState>,
    session: Session,
    Extension(ip): Extension<ClientIp>,
    Posted(pairs): Posted<Vec<(String, String)>>,
) -> Response {
    let mut posted = PostedForm(pairs);
    // Out of the submission before anything reads it, a form tap included.
    let given = account_proof::take_given(&mut posted);
    let Some(user) = helpers::session_user(&state, &session).await else {
        return failure(&state, &ip.0).await;
    };
    let action = posted.get("action").unwrap_or_default();
    if !matches!(action, "link" | "unlink") {
        return failure(&state, &ip.0).await;
    }
    let viewer = helpers::user_context_for(&state, &user).await;
    let validated =
        match admin_form::check_as(&state, &session, &viewer, &posted, &form_id(action), vec![])
            .await
        {
            Ok(form) => form,
            Err(Err(response)) => return response,
            Err(Ok(_)) => return helpers::render_error("Submit the linked accounts form again."),
        };
    let choice = posted.get("choice").unwrap_or_default();
    if action == "link" {
        let asking = account_proof::Asking {
            session: &session,
            purpose: Purpose::LinkProvider,
            ip: &ip.0,
        };
        if let Err(refused) = account_proof::check(&state, &user, asking, given).await {
            use account_proof::Why;
            return match refused.why {
                Why::Limited(retry) => crate::middleware::rate_limit_response(retry),
                Why::Failed => helpers::render_server_error("Unable to load linked accounts."),
                _ => {
                    let message = refused.message();
                    let problem = match refused.field() {
                        Some(field) => crate::form::ValidationError::field(field, message),
                        None => crate::form::ValidationError::form(message),
                    };
                    let page = render(&state, &session, &user, &[problem]).await;
                    (axum::http::StatusCode::UNPROCESSABLE_ENTITY, page).into_response()
                }
            };
        }
    }
    let result = if action == "link" {
        begin(&state, &session, choice.into(), None, Some(user.id), &ip.0).await
    } else {
        unlink(&state, user.id, choice)
            .await
            .map(|()| PATH.to_owned())
    };
    match result {
        Ok(path) => {
            state
                .forms()
                .submitted(
                    &validated,
                    &posted,
                    None,
                    &crate::routes::item_form::tap_state(&state, &viewer),
                )
                .await;
            if action == "link" {
                continue_to(&path)
            } else {
                Redirect::to(&path).into_response()
            }
        }
        Err(_) if action == "unlink" => {
            state
                .security_audit()
                .emit(
                    crate::audit::SecurityEvent::failure(
                        crate::audit::SecurityEventKind::CredentialRemovalBlocked,
                    )
                    .user(user.id)
                    .detail("method", "external_unlink"),
                )
                .await;
            helpers::render_error(
                "Could not unlink this account. Keep another sign in method before removing it.",
            )
        }
        Err(_) => failure(&state, &ip.0).await,
    }
}

async fn unlink(state: &AppState, user: Uuid, choice: &str) -> Result<()> {
    let id = Uuid::parse_str(choice)?;
    let mut tx = state.db().begin().await?;
    let has_password: bool =
        sqlx::query_scalar("SELECT pass <> '' FROM users WHERE id=$1 FOR UPDATE")
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
    let passkey: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM webauthn_credentials WHERE user_id=$1)")
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
    let local_sign_in = has_password || (passkey && state.webauthn().is_some());
    if !local_sign_in {
        let others = sqlx::query_as::<_, (String, Option<serde_json::Value>)>(
            "SELECT e.issuer,
                    (SELECT value FROM site_config WHERE key = $4 || e.provider
                     AND tenant_id IN ($1, $5) ORDER BY (tenant_id = $1) DESC LIMIT 1)
             FROM external_identity e WHERE e.tenant_id = $1 AND e.user_id = $2 AND e.id <> $3",
        )
        .bind(write_tenant())
        .bind(user)
        .bind(id)
        .bind(PREFIX)
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .fetch_all(&mut *tx)
        .await?;
        let available = others.iter().any(|(issuer, config)| {
            config
                .as_ref()
                .and_then(serde_json::Value::as_str)
                .and_then(|raw| serde_json::from_str::<Provider>(raw).ok())
                .is_some_and(|p| {
                    p.enabled
                        && !p.client_id.is_empty()
                        && match p.kind.as_str() {
                            "oidc" => p.issuer == *issuer,
                            "oauth2" => p.userinfo_url == *issuer,
                            _ => false,
                        }
                })
        });
        ensure!(available, "last sign in method");
    }
    let removed =
        sqlx::query("DELETE FROM external_identity WHERE tenant_id=$1 AND user_id=$2 AND id=$3")
            .bind(write_tenant())
            .bind(user)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    ensure!(removed.rows_affected() == 1, "missing link");
    tx.commit().await?;
    Ok(())
}

/// The answer to "Link provider": a page that sends the browser on to the
/// provider's sign in address `url`.
///
/// Not a redirect: a browser holds the redirect that answers a form post to
/// the policy's `form-action 'self'` (B364), and the provider's address is
/// known only once its discovery document is read, after the linked accounts
/// page was served, so that page cannot name it. A page is not held to
/// `form-action`: this one moves on at once with a refresh, and shows a link
/// for a browser that does not follow one.
fn continue_to(url: &str) -> Response {
    let url = tera::escape_html(url);
    Html(format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"refresh\" content=\"0;url={url}\">\
         <title>Continue to the provider</title></head>\
         <body><p><a href=\"{url}\">Continue to the provider</a></p></body></html>"
    ))
    .into_response()
}
