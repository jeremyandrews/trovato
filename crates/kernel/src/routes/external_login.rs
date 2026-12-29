//! Browser ceremonies for the external login plugin.
use super::linked_accounts;
use crate::external_identity as protocol;

use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Router,
    extract::{Path, Query, State},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use protocol::{Endpoints, Identity, Provider};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tower_sessions::Session;
use uuid::Uuid;

use super::{
    account::{AccountRoute, Param},
    auth::{SESSION_USER_ID, is_safe_destination, setup_session},
};
use crate::{
    audit::{SecurityEvent, SecurityEventKind},
    middleware::ClientIp,
    models::{SiteConfig, User},
    redis_conn::BoundedRedis,
    state::AppState,
    tenant_scope::write_tenant,
};

pub(super) const PREFIX: &str = "plugin.trovato_oidc_login.provider_";
const BINDING: &str = "external_login_binding";
const PENDING: &str = "external_login_pending";

#[derive(Serialize, Deserialize)]
struct Ceremony {
    provider: String,
    config_hash: Vec<u8>,
    endpoints: Endpoints,
    callback: String,
    verifier: String,
    nonce: String,
    tenant: Uuid,
    user: Option<Uuid>,
    destination: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Pending {
    config_hash: Vec<u8>,
    identity: Identity,
    provider: String,
    tenant: Uuid,
    expected: Option<Uuid>,
    deadline: i64,
    destination: String,
}

fn random() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

// The namespaced provider key must fit site_config.key (64 characters).
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 29
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

async fn config(state: &AppState, key: &str) -> Result<(Provider, Vec<u8>)> {
    ensure!(valid_key(key), "invalid provider");
    let value = SiteConfig::get_for_tenant(state.db(), &format!("{PREFIX}{key}"), write_tenant())
        .await?
        .context("missing provider")?;
    let raw = value.as_str().context("invalid configuration")?;
    let provider: Provider = serde_json::from_str(raw)?;
    ensure!(provider.enabled, "provider disabled");
    Ok((provider, Sha256::digest(raw.as_bytes()).to_vec()))
}

#[derive(Serialize)]
pub(super) struct Button {
    pub(super) key: String,
    pub(super) text: String,
    icon: String,
}

pub(super) async fn buttons(state: &AppState) -> Result<Vec<Button>> {
    if !state.is_plugin_enabled(crate::plugin::names::OIDC_LOGIN) {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as::<_, (String, serde_json::Value)>(
        "SELECT DISTINCT ON (key) key, value FROM site_config
         WHERE starts_with(key, $1) AND tenant_id IN ($2, $3)
         ORDER BY key, (tenant_id = $2) DESC",
    )
    .bind(PREFIX)
    .bind(write_tenant())
    .bind(crate::models::tenant::DEFAULT_TENANT_ID)
    .fetch_all(state.db())
    .await?;
    let mut buttons = Vec::new();
    for (name, value) in rows {
        let key = name.trim_start_matches(PREFIX);
        let Some(p) = value
            .as_str()
            .and_then(|s| serde_json::from_str::<Provider>(s).ok())
        else {
            continue;
        };
        if p.enabled && valid_key(key) {
            let text = if p.button.is_empty() {
                format!("Continue with {}", p.label)
            } else {
                p.button
            };
            buttons.push(Button {
                key: key.to_owned(),
                text,
                icon: p.icon,
            });
        }
    }
    Ok(buttons)
}

pub(super) async fn failure(state: &AppState, ip: &str) -> Response {
    let _ = state
        .lockout()
        .record_failed_attempt(&format!("external:{ip}"), ip)
        .await;
    state
        .security_audit()
        .emit(
            SecurityEvent::failure(SecurityEventKind::LoginFailed)
                .ip(ip)
                .detail("method", "external"),
        )
        .await;
    crate::error::AppError::with_status(
        axum::http::StatusCode::UNAUTHORIZED,
        "External sign in could not be completed.",
    )
    .into_response()
}

async fn start(
    State(state): State<AppState>,
    session: Session,
    Path(key): Path<String>,
    query: Result<Query<super::auth::LoginQuery>, axum::extract::rejection::QueryRejection>,
    Extension(ip): Extension<ClientIp>,
) -> Response {
    let Ok(Query(query)) = query else {
        return failure(&state, &ip.0).await;
    };
    match begin(&state, &session, key, query.destination, None, &ip.0).await {
        Ok(url) => Redirect::to(&url).into_response(),
        Err(_) => failure(&state, &ip.0).await,
    }
}

pub(super) async fn begin(
    state: &AppState,
    session: &Session,
    key: String,
    destination: Option<String>,
    user: Option<Uuid>,
    ip: &str,
) -> Result<String> {
    ensure!(
        session.get::<Uuid>(SESSION_USER_ID).await? == user,
        "account mismatch"
    );
    ensure!(
        !state
            .lockout()
            .is_locked(&format!("external:{ip}"), ip)
            .await?,
        "locked"
    );
    let (provider, config_hash) = config(state, &key).await?;
    let endpoints = provider
        .endpoints(&protocol::Transport(&state.tap_services().http_allow))
        .await?;
    let callback = format!(
        "{}/user/external/{key}/callback",
        state.base_url().trim_end_matches('/')
    );
    let state_token = random();
    let pending = Ceremony {
        provider: key,
        config_hash,
        endpoints,
        callback,
        verifier: random(),
        nonce: random(),
        tenant: write_tenant(),
        user,
        destination: destination
            .filter(|s| is_safe_destination(s))
            .unwrap_or_else(|| "/".into()),
    };
    let url = provider.authorize(
        &pending.endpoints,
        &pending.callback,
        &state_token,
        &pending.verifier,
        &pending.nonce,
    )?;
    let mut redis = state.redis().bounded_connection().await?;
    redis::cmd("SET")
        .arg(format!("oidc:{state_token}"))
        .arg(serde_json::to_string(&pending)?)
        .arg("EX")
        .arg(300)
        .query_async::<()>(&mut redis)
        .await?;
    session.insert(BINDING, state_token).await?;
    Ok(url.into())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Callback {
    state: String,
    code: String,
}

async fn callback(
    State(state): State<AppState>,
    session: Session,
    Path(key): Path<String>,
    query: Result<Query<Callback>, axum::extract::rejection::QueryRejection>,
    Extension(ip): Extension<ClientIp>,
) -> Response {
    let Ok(Query(query)) = query else {
        return failure(&state, &ip.0).await;
    };
    match finish(&state, &session, &key, query, &ip.0).await {
        Ok(path) => Redirect::to(&path).into_response(),
        Err(_) => failure(&state, &ip.0).await,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Match {
    Login(Uuid),
    ConfirmLocal(Uuid),
    Register,
}

fn match_account(
    linked: Option<Uuid>,
    verified_match: Option<Uuid>,
    trusted: bool,
    registration_open: bool,
) -> Result<Match> {
    if let Some(id) = linked {
        return Ok(Match::Login(id));
    }
    if let Some(id) = verified_match {
        return Ok(if trusted {
            Match::Login(id)
        } else {
            Match::ConfirmLocal(id)
        });
    }
    ensure!(registration_open, "registration closed");
    Ok(Match::Register)
}

async fn finish(
    state: &AppState,
    session: &Session,
    key: &str,
    query: Callback,
    ip: &str,
) -> Result<String> {
    ensure!(
        !query.state.is_empty()
            && session.get::<String>(BINDING).await?.as_deref() == Some(&query.state),
        "state mismatch"
    );
    let mut redis = state.redis().bounded_connection().await?;
    let raw: String = redis::cmd("GETDEL")
        .arg(format!("oidc:{}", query.state))
        .query_async(&mut redis)
        .await?;
    let pending: Ceremony = serde_json::from_str(&raw)?;
    let current = session.get::<Uuid>(SESSION_USER_ID).await?;
    ensure!(
        pending.tenant == write_tenant()
            && pending.provider == key
            && pending.user == current
            && !query.code.is_empty(),
        "ceremony mismatch"
    );
    ensure!(
        !state
            .lockout()
            .is_locked(&format!("external:{ip}"), ip)
            .await?,
        "locked"
    );
    let (provider, hash) = config(state, key).await?;
    ensure!(hash == pending.config_hash, "provider changed");
    let identity = provider
        .exchange(
            &protocol::Transport(&state.tap_services().http_allow),
            &pending.endpoints,
            &pending.callback,
            &query.code,
            &pending.verifier,
            &pending.nonce,
        )
        .await?;
    if let Some(user) = current {
        ensure!(
            super::helpers::session_user(state, session)
                .await
                .is_some_and(|u| u.id == user),
            "account unavailable"
        );
        link(state.db(), key, &identity, user, None).await?;
        return Ok("/user/linked-accounts".into());
    }
    let linked: Option<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM external_identity
         WHERE tenant_id=$1 AND provider=$2 AND issuer=$3 AND subject=$4",
    )
    .bind(write_tenant())
    .bind(key)
    .bind(&identity.issuer)
    .bind(&identity.subject)
    .fetch_optional(state.db())
    .await?;
    let matched = if linked.is_none() && identity.verified && !identity.email.is_empty() {
        let ids = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM users WHERE lower(mail)=lower($1) AND tenant_id = $2 LIMIT 2",
        )
        .bind(&identity.email)
        .bind(write_tenant())
        .fetch_all(state.db())
        .await?;
        ensure!(ids.len() <= 1, "ambiguous email");
        ids.first().copied()
    } else {
        None
    };
    let registration_open = linked.is_none()
        && matched.is_none()
        && super::auth::registration_mode(state).await.is_open();
    let decision = match_account(linked, matched, provider.trusted_email, registration_open)?;
    if let Match::Login(id) = decision {
        let user = User::find_by_id(state.db(), id)
            .await?
            .context("unknown user")?;
        use crate::services::access_rule::{RuleType, is_blocked};
        ensure!(
            user.is_active()
                && !user.is_service()
                && !state.lockout().is_locked(&user.name, ip).await?
                && !is_blocked(state.db(), RuleType::Username, &user.name).await
                && !is_blocked(state.db(), RuleType::Host, ip).await,
            "account unavailable"
        );
        if linked.is_none() || identity.refresh_ciphertext.is_some() {
            link(
                state.db(),
                key,
                &identity,
                id,
                linked.is_none().then_some(identity.email.as_str()),
            )
            .await?;
        }
        setup_session(session, id, false)
            .await
            .map_err(|_| anyhow::anyhow!("session failed"))?;
        super::webauthn::notify_stale_passkeys(state, session, id).await;
        if state.users().record_login(&user).await.is_err() {
            tracing::warn!("Failed to record external sign in");
        }
        let _ = state.lockout().clear_attempts(&user.name, ip).await;
        let _ = state
            .lockout()
            .clear_attempts(&format!("external:{ip}"), ip)
            .await;
        state
            .security_audit()
            .emit(
                SecurityEvent::new(SecurityEventKind::LoginSucceeded)
                    .user(id)
                    .ip(ip)
                    .detail("method", "external"),
            )
            .await;
        return Ok(pending.destination);
    }
    let path = if matches!(decision, Match::ConfirmLocal(_)) {
        session
            .insert(
                super::auth::SESSION_LOGIN_NOTICE,
                "Sign in to your local account to link this provider.",
            )
            .await?;
        "/user/login"
    } else {
        "/user/register"
    };
    session
        .insert(
            PENDING,
            Pending {
                config_hash: hash,
                identity,
                provider: key.to_owned(),
                tenant: write_tenant(),
                expected: matched,
                deadline: chrono::Utc::now().timestamp() + 600,
                destination: pending.destination,
            },
        )
        .await?;
    Ok(path.into())
}

async fn link<'e>(
    db: impl sqlx::PgExecutor<'e>,
    key: &str,
    identity: &Identity,
    id: Uuid,
    matching_email: Option<&str>,
) -> Result<()> {
    let owner: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO external_identity (tenant_id, provider, issuer, subject, user_id, refresh_ciphertext)
         SELECT $1, $2, $3, $4, id, $6 FROM users
         WHERE id = $5 AND tenant_id = $1 AND ($7::text IS NULL OR (lower(mail) = lower($7) AND status = 1))
         ON CONFLICT (tenant_id, provider, issuer, subject) DO UPDATE
         SET refresh_ciphertext = COALESCE(EXCLUDED.refresh_ciphertext, external_identity.refresh_ciphertext)
         WHERE external_identity.user_id = EXCLUDED.user_id
         RETURNING user_id",
    )
    .bind(write_tenant())
    .bind(key)
    .bind(&identity.issuer)
    .bind(&identity.subject)
    .bind(id)
    .bind(&identity.refresh_ciphertext)
    .bind(matching_email)
    .fetch_optional(db)
    .await?;
    ensure!(owner == Some(id), "identity already linked");
    Ok(())
}

pub(super) async fn prefill(session: &Session) -> Option<serde_json::Value> {
    let p = session.get::<Pending>(PENDING).await.ok()??;
    (p.expected.is_none()
        && p.deadline >= chrono::Utc::now().timestamp()
        && p.tenant == write_tenant())
    .then(|| serde_json::json!({"username":p.identity.name,"mail":p.identity.email}))
}

impl Pending {
    pub(super) async fn attach_registration(
        &self,
        transaction: &mut sqlx::PgConnection,
        user: Uuid,
    ) -> Result<()> {
        link(transaction, &self.provider, &self.identity, user, None).await
    }
}

pub(super) async fn registration(state: &AppState, session: &Session) -> Result<Pending> {
    let p = session
        .get::<Pending>(PENDING)
        .await?
        .context("missing registration")?;
    ensure!(
        state.is_plugin_enabled(crate::plugin::names::OIDC_LOGIN)
            && p.expected.is_none()
            && p.deadline >= chrono::Utc::now().timestamp()
            && p.tenant == write_tenant()
            && config(state, &p.provider).await?.1 == p.config_hash,
        "registration expired"
    );
    Ok(p)
}

pub(super) async fn clear_pending(session: &Session) {
    let _ = session.remove::<Pending>(PENDING).await;
}

pub(super) async fn after_local_login(
    state: &AppState,
    session: &Session,
    id: Uuid,
) -> Option<String> {
    match complete_local(state, session, id).await {
        Ok(destination) => destination,
        Err(_) => {
            state
                .security_audit()
                .emit(
                    SecurityEvent::failure(SecurityEventKind::LoginFailed)
                        .user(id)
                        .detail("method", "external")
                        .detail("phase", "link_after_local_login"),
                )
                .await;
            super::flash::set(
                session,
                super::flash::Level::Warning,
                "Signed in. The external account could not be linked.",
            )
            .await;
            None
        }
    }
}

async fn complete_local(state: &AppState, session: &Session, id: Uuid) -> Result<Option<String>> {
    let Some(p) = session.remove::<Pending>(PENDING).await? else {
        return Ok(None);
    };
    if p.expected != Some(id)
        || p.tenant != write_tenant()
        || p.deadline < chrono::Utc::now().timestamp()
    {
        return Ok(None);
    }
    ensure!(
        state.is_plugin_enabled(crate::plugin::names::OIDC_LOGIN),
        "plugin disabled"
    );
    ensure!(
        config(state, &p.provider).await?.1 == p.config_hash,
        "provider changed"
    );
    link(state.db(), &p.provider, &p.identity, id, None).await?;
    Ok(Some(p.destination))
}

pub(crate) const ACCOUNT_ROUTES: &[AccountRoute] = &[
    AccountRoute {
        path: "/user/linked-accounts",
        param: Param::Any,
        methods: || get(linked_accounts::page).post(linked_accounts::change),
    },
    AccountRoute {
        path: "/user/external/{provider}/start",
        param: Param::Any,
        methods: || get(start),
    },
    AccountRoute {
        path: "/user/external/{provider}/callback",
        param: Param::Any,
        methods: || get(callback),
    },
];

pub(crate) fn router() -> Router<AppState> {
    super::account::serve(Router::new(), ACCOUNT_ROUTES).route_layer(
        axum::middleware::map_response(|response: Response| async move {
            use axum::http::header::{CACHE_CONTROL, REFERRER_POLICY};
            (
                [
                    (CACHE_CONTROL, "no-store"),
                    (REFERRER_POLICY, "no-referrer"),
                ],
                response,
            )
                .into_response()
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matching_prefers_a_link_and_requires_trust_for_email() {
        let linked = Uuid::from_u128(1);
        let email = Uuid::from_u128(2);
        assert_eq!(
            match_account(Some(linked), Some(email), true, false).ok(),
            Some(Match::Login(linked))
        );
        assert_eq!(
            match_account(None, Some(email), true, false).ok(),
            Some(Match::Login(email))
        );
        assert_eq!(
            match_account(None, Some(email), false, true).ok(),
            Some(Match::ConfirmLocal(email))
        );
        assert_eq!(
            match_account(None, None, true, true).ok(),
            Some(Match::Register)
        );
        assert!(match_account(None, None, true, false).is_err());
    }
}
