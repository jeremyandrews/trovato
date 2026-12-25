//! The authorization server: consents, codes and tokens (B419g).
//!
//! A client ([`super::oauth_client`]) asks for a person's consent at
//! `/oauth/authorize`, gets a code, and exchanges it for an access token and a
//! refresh token (OAuth 2.1: authorization code with PKCE, `S256` only).
//!
//! # What a token is
//!
//! A JWT signed with `JWT_SECRET`, minted by one site (`iss`) for one resource
//! (`aud`, the site's `/mcp`). Its signature is necessary and never sufficient:
//! every token names its **family** (`fid`), the row of the sign in it descends
//! from, and [`resolve`] reads that row, its consent, its client and the account
//! on every request. So ending any of the four ends the token at once, and what
//! the token may do is what the person's consent says now, not what the token
//! said when it was signed.
//!
//! # Refresh tokens
//!
//! One refresh token of a family is good at a time: the one whose id the family
//! row holds. Using it replaces it. Presenting any other one means a copy is in
//! someone else's hands, and since nobody can tell whose copy is the client's,
//! the whole family is deleted.
//!
//! # Rights
//!
//! [`resolve`] answers with the same [`TokenHolder`] an API token does, holding a
//! grant of the consented scope and never `apply`, so
//! [`crate::auth_scope::effective_rights`] decides for both.

use std::sync::LazyLock;

use anyhow::{Context, Result};
use chrono::DateTime;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::debug;
use uuid::Uuid;

use super::api_token::TokenHolder;
use super::oauth_client::{self, Client, ScopeLimit};
use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::auth_scope::{Scope, TokenGrant};
use crate::redis_conn::BoundedRedis;
use crate::state::AppState;
use crate::tenant_scope::write_tenant;
use crate::tools::Credential;

/// How long an access token lives, in seconds. Revoking does not wait for it.
const ACCESS_TOKEN_LIFETIME: i64 = 3600;

/// How long a sign in lasts without being used, in seconds (30 days). Each
/// refresh starts it again.
const REFRESH_TOKEN_LIFETIME: i64 = 30 * 86_400;

/// How long an authorization code lives, in seconds.
const CODE_LIFETIME: u64 = 60;

/// How long a used code is remembered, in seconds, so that a second use of it
/// ends what the first one gave.
const USED_CODE_LIFETIME: u64 = 3600;

/// What takes the place of a used code's family once the code is used again.
const CODE_USED_TWICE: &str = "used twice";

/// Take a code (`KEYS[1]`) and mark it used (`KEYS[2]`) by the family `ARGV[1]`
/// for `ARGV[2]` seconds, in one step, so that no second use finds neither. A
/// code already taken has its mark replaced by `ARGV[3]`, and only a mark that is
/// there: an unknown code leaves nothing behind. Answers what the code stood for,
/// or the mark there was.
static TAKE_CODE: LazyLock<redis::Script> = LazyLock::new(|| {
    redis::Script::new(
        r"local data = redis.call('GETDEL', KEYS[1])
          if data then
            redis.call('SET', KEYS[2], ARGV[1], 'EX', ARGV[2])
            return {data, false}
          end
          return {false, redis.call('SET', KEYS[2], ARGV[3], 'XX', 'GET', 'KEEPTTL')}",
    )
});

/// Every scope, narrowest first: what both metadata documents list.
pub const SCOPES: [Scope; 3] = [Scope::ContentRead, Scope::ContentWrite, Scope::Full];

/// The widest scope the space separated `requested` names, ignoring names the
/// site does not have. `None` when it names none of them.
pub fn widest_scope(requested: &str) -> Option<Scope> {
    requested.split_whitespace().filter_map(Scope::parse).max()
}

/// The resource every token is for: the site's MCP endpoint.
pub fn resource_of(base_url: &str) -> String {
    format!("{base_url}{}", crate::routes::mcp::PATH)
}

/// What kind of token a JWT is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TokenKind {
    Access,
    Refresh,
}

/// The claims of a token.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Claims {
    /// The site that minted it: its base URL.
    iss: String,
    /// The account it acts as.
    sub: Uuid,
    /// The resource it is for.
    aud: String,
    iat: i64,
    exp: i64,
    /// The token's own id.
    jti: Uuid,
    /// The family it belongs to.
    fid: Uuid,
    client_id: String,
    /// The scope as it was signed, for a client that looks. The site reads the
    /// family.
    scope: String,
    token_type: TokenKind,
}

/// Why the token endpoint refused, in the words of RFC 6749 section 5.2.
#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    /// A parameter is missing or malformed.
    #[error("{0}")]
    InvalidRequest(&'static str),
    /// The client is unknown, revoked, or did not prove itself.
    #[error("unknown client, or the client did not prove itself")]
    InvalidClient,
    /// The code or refresh token is no good.
    #[error("the code or refresh token is invalid, expired, already used or revoked")]
    InvalidGrant,
    /// The resource asked for is not this site's.
    #[error("the resource is not this site's MCP endpoint")]
    InvalidTarget,
    /// The client may not use this grant.
    #[error("the client may not use this grant")]
    UnauthorizedClient,
    /// Something broke. The detail is logged, never sent.
    #[error("internal error")]
    Internal(#[from] anyhow::Error),
}

impl OAuthError {
    /// The error code a client reads.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::InvalidClient => "invalid_client",
            Self::InvalidGrant => "invalid_grant",
            Self::InvalidTarget => "invalid_target",
            Self::UnauthorizedClient => "unauthorized_client",
            Self::Internal(_) => "server_error",
        }
    }
}

/// What the token endpoint answers (RFC 6749 section 5.1).
#[derive(Debug, Clone, Serialize)]
pub struct TokenResponse {
    /// The access token.
    pub access_token: String,
    /// Always `Bearer`.
    pub token_type: &'static str,
    /// The access token's lifetime in seconds.
    pub expires_in: i64,
    /// The refresh token that replaces the one just used.
    pub refresh_token: String,
    /// What the person gave, which may be less than was asked.
    pub scope: &'static str,
}

/// What a code stands for, kept in Redis until it is exchanged.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CodeData {
    tenant_id: Uuid,
    consent_id: Uuid,
    client_id: String,
    user_id: Uuid,
    scope: Scope,
    /// The redirect address the code was sent to.
    redirect_uri: String,
    code_challenge: String,
}

/// A person's consent to one client on one site.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Consent {
    /// The row.
    pub id: Uuid,
    /// The scope given.
    pub scope: String,
    /// The widest scope the client had asked for then.
    pub requested: String,
    /// Where the code went.
    pub redirect_uri: String,
}

/// A consent as the person who gave it sees it.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ConsentSummary {
    /// The row, which names it on the account page.
    pub id: Uuid,
    /// What the client is called.
    pub name: String,
    /// The host codes went to, as an address.
    pub redirect_uri: String,
    /// The scope given.
    pub scope: String,
    /// When it was given or last changed.
    pub changed: i64,
}

/// The keys tokens are signed and checked with.
#[derive(Clone)]
pub struct OAuthService {
    pool: PgPool,
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
}

impl std::fmt::Debug for OAuthService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthService").finish_non_exhaustive()
    }
}

impl OAuthService {
    /// A service signing with HMAC-SHA256 under `jwt_secret`, at least 32 bytes
    /// from the environment.
    pub fn new(pool: PgPool, jwt_secret: &[u8]) -> Self {
        Self {
            pool,
            encoding_key: EncodingKey::from_secret(jwt_secret),
            decoding_key: DecodingKey::from_secret(jwt_secret),
        }
    }

    /// The client `client_id` when `client_secret` is its secret. `None` for an
    /// unknown client, a public one, or a wrong secret.
    ///
    /// # Errors
    ///
    /// When a table cannot be read.
    pub async fn validate_client_credentials(
        &self,
        client_id: &str,
        client_secret: &str,
    ) -> Result<Option<Client>> {
        match oauth_client::find(&self.pool, client_id).await? {
            Some(client) if client.is_confidential() && client.proves(client_secret).await? => {
                Ok(Some(client))
            }
            _ => Ok(None),
        }
    }

    fn sign(&self, claims: &Claims) -> Result<String> {
        jsonwebtoken::encode(&Header::new(Algorithm::HS256), claims, &self.encoding_key)
            .context("failed to sign a token")
    }

    /// The claims of `token`, when this site minted it for its own MCP endpoint
    /// and it has not expired.
    fn verify(&self, token: &str, base_url: &str, kind: TokenKind) -> Option<Claims> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.leeway = 0;
        validation.set_issuer(&[base_url]);
        validation.set_audience(&[resource_of(base_url)]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        match jsonwebtoken::decode::<Claims>(token, &self.decoding_key, &validation) {
            Ok(data) if data.claims.token_type == kind => Some(data.claims),
            Ok(_) => None,
            Err(e) => {
                debug!(error = %e, "an OAuth token was not accepted");
                None
            }
        }
    }

    /// The pair of tokens for the family `fid`, whose refresh token is
    /// `refresh_id`.
    fn token_pair(
        &self,
        base_url: &str,
        fid: Uuid,
        refresh_id: Uuid,
        user_id: Uuid,
        client_id: &str,
        scope: Scope,
        now: i64,
    ) -> Result<TokenResponse> {
        let claims = |jti, lifetime, token_type| Claims {
            iss: base_url.to_string(),
            sub: user_id,
            aud: resource_of(base_url),
            iat: now,
            exp: now + lifetime,
            jti,
            fid,
            client_id: client_id.to_string(),
            scope: scope.as_str().to_string(),
            token_type,
        };
        Ok(TokenResponse {
            access_token: self.sign(&claims(
                Uuid::now_v7(),
                ACCESS_TOKEN_LIFETIME,
                TokenKind::Access,
            ))?,
            token_type: "Bearer",
            expires_in: ACCESS_TOKEN_LIFETIME,
            refresh_token: self.sign(&claims(
                refresh_id,
                REFRESH_TOKEN_LIFETIME,
                TokenKind::Refresh,
            ))?,
            scope: scope.as_str(),
        })
    }
}

/// Whether `value` has the shape of a compact JWS, as every token minted here
/// does and no API token (64 hex characters) ever does: three dot separated
/// segments of base64url characters. It decides which kind of token a bearer
/// value is, and nothing about whether it is good.
pub fn looks_like_token(value: &str) -> bool {
    let mut segments = 0;
    for segment in value.split('.') {
        segments += 1;
        if segment.is_empty()
            || !segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'=')
        {
            return false;
        }
    }
    segments == 3
}

/// A sign in that stands: its family, consent and client are all there.
#[derive(Debug, Clone, sqlx::FromRow)]
struct LiveRow {
    user_id: Uuid,
    client_id: String,
    family_scope: String,
    consent_scope: String,
    /// The scopes a configured client is limited to; none for any other client.
    client_scopes: Option<serde_json::Value>,
    expires: i64,
}

/// The sign in `family`, when nothing it depends on has ended, and what it may
/// do now.
struct Live {
    user_id: Uuid,
    client_id: String,
    scope: Scope,
    expires: i64,
}

async fn live(pool: &PgPool, family: Uuid) -> Result<Option<Live>> {
    let row: Option<LiveRow> = sqlx::query_as(
        "SELECT c.user_id, c.client_id, f.scope AS family_scope, c.scope AS consent_scope, \
                o.scopes AS client_scopes, f.expires \
         FROM oauth_token_family f JOIN oauth_consent c ON c.id = f.consent_id \
         LEFT JOIN oauth_client o ON o.client_id = c.client_id \
         WHERE f.id = $1 AND c.tenant_id = $2 AND f.expires > $3 \
           AND (o.client_id IS NOT NULL \
             OR EXISTS (SELECT 1 FROM oauth_registered_client r \
                        WHERE r.tenant_id = c.tenant_id AND r.client_id = c.client_id \
                          AND r.revoked IS NULL))",
    )
    .bind(family)
    .bind(write_tenant())
    .bind(chrono::Utc::now().timestamp())
    .fetch_optional(pool)
    .await
    .context("failed to read an OAuth sign in")?;
    Ok(row.and_then(|row| {
        // The narrowest of what this sign in got, what the person's consent says
        // now and what the client may hold now. A scope that does not parse
        // grants nothing.
        let mut scope = Scope::parse(&row.family_scope)?.min(Scope::parse(&row.consent_scope)?);
        if let Some(allowed) = row.client_scopes {
            scope = ScopeLimit::stored(allowed).narrow(scope)?;
        }
        Some(Live {
            user_id: row.user_id,
            client_id: row.client_id,
            scope,
            expires: row.expires,
        })
    }))
}

/// The grant of the sign in `family` as it stands now, for `user_id` through
/// `client_id`; `None` when it has ended. For a caller that holds the credential
/// and not the token (the tool invoker, which asks on every call).
///
/// # Errors
///
/// When the tables cannot be read.
pub async fn live_grant(
    state: &AppState,
    family: Uuid,
    user_id: Uuid,
    client_id: &str,
) -> Result<Option<TokenGrant>> {
    if state.oauth().is_none() {
        return Ok(None);
    }
    Ok(live(state.db(), family)
        .await?
        .filter(|live| live.user_id == user_id && live.client_id == client_id)
        .map(|live| grant_of(live.scope, live.expires)))
}

/// What a consented scope allows. Never `apply`: over OAuth a write is a
/// proposal, whatever the person consented to.
fn grant_of(scope: Scope, expires: i64) -> TokenGrant {
    let grant = TokenGrant::new(&[scope]);
    match DateTime::from_timestamp(expires, 0) {
        Some(at) => grant.expires_at(at),
        None => grant,
    }
}

/// The account the access token `raw` acts as, or `None` when it does not
/// authenticate anyone here: not minted by this site for its MCP endpoint,
/// expired, or its sign in, consent, client or account has ended.
///
/// # Errors
///
/// When the tables cannot be read.
pub async fn resolve(state: &AppState, raw: &str) -> Result<Option<TokenHolder>> {
    let Some(oauth) = state.oauth() else {
        return Ok(None);
    };
    let Some(claims) = oauth.verify(raw, &state.base_url(), TokenKind::Access) else {
        return Ok(None);
    };
    let Some(live) = live(state.db(), claims.fid)
        .await?
        .filter(|live| live.user_id == claims.sub && live.client_id == claims.client_id)
    else {
        return Ok(None);
    };
    let Some(user) = active_user(state, live.user_id).await? else {
        return Ok(None);
    };
    Ok(Some(TokenHolder {
        credential: Credential::OAuth {
            client_id: live.client_id,
            id: Some(claims.fid),
        },
        user,
        grant: grant_of(live.scope, claims.exp),
    }))
}

async fn active_user(state: &AppState, id: Uuid) -> Result<Option<crate::models::User>> {
    Ok(state
        .users()
        .find_by_id(id)
        .await
        .context("failed to load an OAuth token's account")?
        .filter(crate::models::User::is_active))
}

/// The consent `user_id` gave `client_id` on this site, if they did.
///
/// # Errors
///
/// When the table cannot be read.
pub async fn consent_of(pool: &PgPool, user_id: Uuid, client_id: &str) -> Result<Option<Consent>> {
    sqlx::query_as(
        "SELECT id, scope, requested, redirect_uri FROM oauth_consent \
         WHERE user_id = $1 AND tenant_id = $2 AND client_id = $3",
    )
    .bind(user_id)
    .bind(write_tenant())
    .bind(client_id)
    .fetch_optional(pool)
    .await
    .context("failed to read a consent")
}

/// Record that `user_id` gave `client_id` the scope `given`, when it had asked
/// for `requested`, and answers go to `redirect_uri`. A second consent replaces
/// the first: a narrower one narrows the sign ins already there.
///
/// # Errors
///
/// When a write fails; then nothing is recorded.
pub async fn give_consent(
    state: &AppState,
    user_id: Uuid,
    client_id: &str,
    given: Scope,
    requested: Scope,
    redirect_uri: &str,
) -> Result<Uuid> {
    let mut tx = state.db().begin().await?;
    let id = sqlx::query_scalar(
        "INSERT INTO oauth_consent \
           (id, tenant_id, user_id, client_id, scope, requested, redirect_uri, created, changed) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8) \
         ON CONFLICT (user_id, tenant_id, client_id) DO UPDATE \
           SET scope = EXCLUDED.scope, requested = EXCLUDED.requested, \
               redirect_uri = EXCLUDED.redirect_uri, changed = EXCLUDED.changed \
         RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(write_tenant())
    .bind(user_id)
    .bind(client_id)
    .bind(given.as_str())
    .bind(requested.as_str())
    .bind(redirect_uri)
    .bind(chrono::Utc::now().timestamp())
    .fetch_one(&mut *tx)
    .await
    .context("failed to store a consent")?;
    state
        .audit_trail()
        .security_in(
            &mut tx,
            SecurityEvent::new(SecurityEventKind::OAuthConsentGranted)
                .user(user_id)
                .subject(client_id)
                .detail("scope", given.as_str()),
        )
        .await?;
    tx.commit().await?;
    Ok(id)
}

/// The consents `user_id` gave on this site, by the client's name.
///
/// # Errors
///
/// When the tables cannot be read.
pub async fn consents_of(pool: &PgPool, user_id: Uuid) -> Result<Vec<ConsentSummary>> {
    sqlx::query_as(
        "SELECT c.id, COALESCE(o.name, r.name, c.client_id) AS name, c.redirect_uri, c.scope, \
                c.changed \
         FROM oauth_consent c \
         LEFT JOIN oauth_client o ON o.client_id = c.client_id \
         LEFT JOIN oauth_registered_client r \
           ON r.tenant_id = c.tenant_id AND r.client_id = c.client_id \
         WHERE c.user_id = $1 AND c.tenant_id = $2 ORDER BY 2, c.id",
    )
    .bind(user_id)
    .bind(write_tenant())
    .fetch_all(pool)
    .await
    .context("failed to list a person's consents")
}

/// Take back the consent `id` that `user_id` gave: every token under it stops
/// working now. Whether there was one.
///
/// # Errors
///
/// When a write fails; then the consent stands.
pub async fn take_back_consent(state: &AppState, user_id: Uuid, id: Uuid) -> Result<bool> {
    let mut tx = state.db().begin().await?;
    let client_id: Option<String> = sqlx::query_scalar(
        "DELETE FROM oauth_consent WHERE id = $1 AND user_id = $2 AND tenant_id = $3 \
         RETURNING client_id",
    )
    .bind(id)
    .bind(user_id)
    .bind(write_tenant())
    .fetch_optional(&mut *tx)
    .await
    .context("failed to take back a consent")?;
    if let Some(client_id) = &client_id {
        state
            .audit_trail()
            .security_in(&mut tx, revoked_event(user_id, client_id, None, "self"))
            .await?;
    }
    tx.commit().await?;
    Ok(client_id.is_some())
}

/// The event of a consent that ended.
pub(super) fn revoked_event(
    user_id: Uuid,
    client_id: &str,
    actor: Option<Uuid>,
    reason: &str,
) -> SecurityEvent {
    SecurityEvent::new(SecurityEventKind::OAuthConsentRevoked)
        .user(user_id)
        .subject(client_id)
        .maybe_actor(actor.filter(|a| *a != user_id))
        .detail("reason", reason)
}

/// End every consent `user_id` gave, on `tx`, the caller's transaction: for an
/// administrator blocking the account. Nothing to do on an install that never
/// ran the plugin that makes the tables.
///
/// # Errors
///
/// When a write fails; the caller's transaction must then roll back.
pub async fn revoke_all_for_user_in(
    state: &AppState,
    tx: &mut sqlx::PgConnection,
    user_id: Uuid,
    actor: Option<Uuid>,
    reason: &str,
) -> Result<usize> {
    if !tables_exist(&mut *tx).await? {
        return Ok(0);
    }
    let clients: Vec<String> =
        sqlx::query_scalar("DELETE FROM oauth_consent WHERE user_id = $1 RETURNING client_id")
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await
            .context("failed to end an account's consents")?;
    state
        .audit_trail()
        .security_all_in(
            tx,
            clients
                .iter()
                .map(|client| revoked_event(user_id, client, actor, reason))
                .collect::<Vec<_>>(),
        )
        .await?;
    Ok(clients.len())
}

/// Whether the plugin's tables are there. The kernel paths that run on every
/// install (blocking an account, cron) ask before touching them.
async fn tables_exist<'e>(executor: impl sqlx::PgExecutor<'e>) -> Result<bool> {
    sqlx::query_scalar("SELECT to_regclass('oauth_token_family') IS NOT NULL")
        .fetch_one(executor)
        .await
        .context("failed to look for the OAuth tables")
}

/// Remove, on every site, the sign ins that expired and the clients that
/// introduced themselves and came to nothing. How many rows went.
///
/// # Errors
///
/// When a statement fails.
pub async fn sweep(pool: &PgPool) -> Result<u64> {
    if !tables_exist(pool).await? {
        return Ok(0);
    }
    let now = chrono::Utc::now().timestamp();
    let families = sqlx::query("DELETE FROM oauth_token_family WHERE expires <= $1")
        .bind(now)
        .execute(pool)
        .await
        .context("failed to remove expired OAuth sign ins")?
        .rows_affected();
    Ok(families + oauth_client::sweep(pool, now).await?)
}

/// Make a code for `client_id` under `consent`, sent to `redirect_uri` and to be
/// exchanged within a minute by whoever holds the verifier of `code_challenge`.
///
/// # Errors
///
/// When Redis cannot be reached.
pub async fn issue_code(
    state: &AppState,
    consent: Uuid,
    user_id: Uuid,
    client_id: &str,
    scope: Scope,
    redirect_uri: &str,
    code_challenge: &str,
) -> Result<String> {
    // Version 4: 122 random bits. A version 7 id would give away its time.
    let code = Uuid::new_v4().to_string();
    let data = CodeData {
        tenant_id: write_tenant(),
        consent_id: consent,
        client_id: client_id.to_string(),
        user_id,
        scope,
        redirect_uri: redirect_uri.to_string(),
        code_challenge: code_challenge.to_string(),
    };
    let mut conn = state
        .redis()
        .bounded_connection()
        .await
        .context("failed to reach Redis")?;
    redis::cmd("SET")
        .arg(format!("oauth:code:{code}"))
        .arg(serde_json::to_string(&data)?)
        .arg("EX")
        .arg(CODE_LIFETIME)
        .query_async::<()>(&mut conn)
        .await
        .context("failed to store an authorization code")?;
    Ok(code)
}

/// The client that calls the token endpoint, once it has proven what it must.
async fn calling_client(
    state: &AppState,
    client_id: &str,
    client_secret: &str,
    grant: &str,
) -> Result<Client, OAuthError> {
    let client = oauth_client::find(state.db(), client_id)
        .await?
        .ok_or(OAuthError::InvalidClient)?;
    if !client.proves(client_secret).await? {
        return Err(OAuthError::InvalidClient);
    }
    if !client.supports_grant(grant) {
        return Err(OAuthError::UnauthorizedClient);
    }
    Ok(client)
}

/// `resource`, when the client names one, must be this site's MCP endpoint.
///
/// # Errors
///
/// [`OAuthError::InvalidTarget`] when it is anything else.
pub fn check_resource(base_url: &str, resource: Option<&str>) -> Result<(), OAuthError> {
    match resource.filter(|r| !r.is_empty()) {
        Some(asked) if asked != resource_of(base_url) => Err(OAuthError::InvalidTarget),
        _ => Ok(()),
    }
}

/// What a client sends to exchange a code.
pub struct CodeExchange<'a> {
    /// The code.
    pub code: &'a str,
    /// The client's id and secret.
    pub client_id: &'a str,
    /// Its secret, empty for a public client.
    pub client_secret: &'a str,
    /// The redirect address, when it repeats it.
    pub redirect_uri: Option<&'a str>,
    /// The PKCE verifier.
    pub code_verifier: &'a str,
    /// The resource, when it names one.
    pub resource: Option<&'a str>,
}

/// Exchange a code for the first tokens of a new family.
///
/// The code is taken out of Redis before anything about it is judged, so it is
/// good once whatever the outcome. A second use of a code that did give tokens
/// ends them.
///
/// # Errors
///
/// The [`OAuthError`] the client is told.
pub async fn exchange_code(
    state: &AppState,
    oauth: &OAuthService,
    ask: CodeExchange<'_>,
) -> Result<TokenResponse, OAuthError> {
    let base_url = state.base_url();
    check_resource(&base_url, ask.resource)?;
    if ask.code.is_empty() || ask.code_verifier.is_empty() {
        return Err(OAuthError::InvalidRequest(
            "code and code_verifier are required",
        ));
    }
    if !is_verifier(ask.code_verifier) {
        return Err(OAuthError::InvalidRequest(
            "code_verifier must be 43 to 128 letters, digits, '-', '.', '_' or '~'",
        ));
    }
    let client = calling_client(
        state,
        ask.client_id,
        ask.client_secret,
        "authorization_code",
    )
    .await?;
    // Every code is a UUID, so nothing else becomes a Redis key.
    let Ok(code) = ask.code.parse::<Uuid>() else {
        return Err(OAuthError::InvalidGrant);
    };
    let mut conn = state
        .redis()
        .bounded_connection()
        .await
        .context("failed to reach Redis")?;
    let family = Uuid::now_v7();
    let (stored, used): (Option<String>, Option<String>) = TAKE_CODE
        .key(format!("oauth:code:{code}"))
        .key(format!("oauth:used:{code}"))
        .arg(family.to_string())
        .arg(USED_CODE_LIFETIME)
        .arg(CODE_USED_TWICE)
        .invoke_async(&mut conn)
        .await
        .context("failed to take an authorization code")?;
    let Some(stored) = stored else {
        // The first use may not have stored its family yet: it looks at the
        // mark again once it has.
        if let Some(family) = used.and_then(|f| f.parse::<Uuid>().ok()) {
            end_reused(state, family, "code").await?;
        }
        return Err(OAuthError::InvalidGrant);
    };
    let data: CodeData = serde_json::from_str(&stored).context("failed to read a code's data")?;
    // OAuth 2.1 no longer has the client repeat its redirect address; one that
    // does must repeat the same.
    let same_redirect = ask
        .redirect_uri
        .filter(|u| !u.is_empty())
        .is_none_or(|repeated| repeated == data.redirect_uri);
    if data.client_id != client.client_id
        || data.tenant_id != write_tenant()
        || !same_redirect
        || !verify_pkce(&data.code_challenge, ask.code_verifier)
        || active_user(state, data.user_id).await?.is_none()
    {
        return Err(OAuthError::InvalidGrant);
    }

    // The consent, or what the client may hold, may have narrowed or gone in the
    // minute since the code was made.
    let given: Option<String> = sqlx::query_scalar("SELECT scope FROM oauth_consent WHERE id = $1")
        .bind(data.consent_id)
        .fetch_optional(state.db())
        .await
        .context("failed to read a code's consent")?;
    let scope = given
        .as_deref()
        .and_then(Scope::parse)
        .and_then(|given| client.narrow(given.min(data.scope)))
        .ok_or(OAuthError::InvalidGrant)?;
    let refresh_id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    let made = sqlx::query(
        "INSERT INTO oauth_token_family (id, consent_id, scope, refresh_id, created, expires) \
         SELECT $1, c.id, $3, $4, $5, $6 FROM oauth_consent c WHERE c.id = $2",
    )
    .bind(family)
    .bind(data.consent_id)
    .bind(scope.as_str())
    .bind(refresh_id)
    .bind(now)
    .bind(now + REFRESH_TOKEN_LIFETIME)
    .execute(state.db())
    .await
    .context("failed to store an OAuth sign in")?
    .rows_affected();
    if made == 0 {
        return Err(OAuthError::InvalidGrant);
    }
    let still: Option<String> = redis::cmd("GET")
        .arg(format!("oauth:used:{code}"))
        .query_async(&mut conn)
        .await
        .context("failed to look at a used authorization code")?;
    if still.as_deref() == Some(CODE_USED_TWICE) {
        end_reused(state, family, "code").await?;
        return Err(OAuthError::InvalidGrant);
    }
    note_use(state.db(), &client.client_id, now).await;
    Ok(oauth.token_pair(
        &base_url,
        family,
        refresh_id,
        data.user_id,
        &client.client_id,
        scope,
        now,
    )?)
}

/// Exchange a refresh token for the next pair of its family.
///
/// # Errors
///
/// The [`OAuthError`] the client is told. A token that was used before ends its
/// family.
pub async fn refresh(
    state: &AppState,
    oauth: &OAuthService,
    refresh_token: &str,
    client_id: &str,
    client_secret: &str,
    resource: Option<&str>,
) -> Result<TokenResponse, OAuthError> {
    let base_url = state.base_url();
    check_resource(&base_url, resource)?;
    let client = calling_client(state, client_id, client_secret, "refresh_token").await?;
    let claims = oauth
        .verify(refresh_token, &base_url, TokenKind::Refresh)
        .filter(|claims| claims.client_id == client.client_id)
        .ok_or(OAuthError::InvalidGrant)?;
    let live = live(state.db(), claims.fid)
        .await?
        .filter(|live| live.user_id == claims.sub && live.client_id == client.client_id)
        .ok_or(OAuthError::InvalidGrant)?;
    if active_user(state, live.user_id).await?.is_none() {
        return Err(OAuthError::InvalidGrant);
    }
    let next = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    // One statement decides: of two uses at once, one finds the id it holds and
    // the other does not. The scope signed is the scope kept, so what is issued
    // for less stays less if the person consents to more later.
    let rotated = sqlx::query(
        "UPDATE oauth_token_family SET refresh_id = $3, expires = $4, scope = $5 \
         WHERE id = $1 AND refresh_id = $2",
    )
    .bind(claims.fid)
    .bind(claims.jti)
    .bind(next)
    .bind(now + REFRESH_TOKEN_LIFETIME)
    .bind(live.scope.as_str())
    .execute(state.db())
    .await
    .context("failed to rotate a refresh token")?
    .rows_affected();
    if rotated == 0 {
        end_reused(state, claims.fid, "refresh_token").await?;
        return Err(OAuthError::InvalidGrant);
    }
    note_use(state.db(), &client.client_id, now).await;
    Ok(oauth.token_pair(
        &base_url,
        claims.fid,
        next,
        live.user_id,
        &client.client_id,
        live.scope,
        now,
    )?)
}

/// End the sign in `token` belongs to, at the request of the client it was
/// issued to (RFC 7009). A token that is not good, or is another client's, is
/// answered the same way: there is nothing of the caller's to revoke.
///
/// # Errors
///
/// [`OAuthError::InvalidClient`] when a client that must prove itself did not.
pub async fn revoke(
    state: &AppState,
    oauth: &OAuthService,
    token: &str,
    client_id: &str,
    client_secret: &str,
) -> Result<(), OAuthError> {
    let base_url = state.base_url();
    let Some(claims) = oauth
        .verify(token, &base_url, TokenKind::Refresh)
        .or_else(|| oauth.verify(token, &base_url, TokenKind::Access))
        .filter(|claims| claims.client_id == client_id)
    else {
        return Ok(());
    };
    if let Some(client) = oauth_client::find(state.db(), client_id).await?
        && !client.proves(client_secret).await?
    {
        return Err(OAuthError::InvalidClient);
    }
    sqlx::query("DELETE FROM oauth_token_family WHERE id = $1")
        .bind(claims.fid)
        .execute(state.db())
        .await
        .context("failed to end an OAuth sign in")?;
    Ok(())
}

/// Delete the family of a refresh token or code used twice, and say so in the
/// security audit.
async fn end_reused(state: &AppState, family: Uuid, what: &'static str) -> Result<()> {
    let ended: Option<(Uuid, String)> = sqlx::query_as(
        "DELETE FROM oauth_token_family f USING oauth_consent c \
         WHERE f.id = $1 AND c.id = f.consent_id RETURNING c.user_id, c.client_id",
    )
    .bind(family)
    .fetch_optional(state.db())
    .await
    .context("failed to end a reused OAuth sign in")?;
    if let Some((user_id, client_id)) = ended {
        tracing::warn!(%family, what, "an OAuth credential was used twice; its sign in was revoked");
        state
            .security_audit()
            .emit(
                SecurityEvent::failure(SecurityEventKind::OAuthTokenReused)
                    .user(user_id)
                    .subject(&client_id)
                    .detail("what", what),
            )
            .await;
    }
    Ok(())
}

/// Record that a client that introduced itself got a token, so the sweep keeps
/// it. A failure is logged: the token is good without it.
async fn note_use(pool: &PgPool, client_id: &str, now: i64) {
    if let Err(e) = sqlx::query(
        "UPDATE oauth_registered_client SET last_used = $3 WHERE tenant_id = $1 AND client_id = $2",
    )
    .bind(write_tenant())
    .bind(client_id)
    .bind(now)
    .execute(pool)
    .await
    {
        tracing::warn!(error = %e, "failed to note an OAuth client's use");
    }
}

/// Whether `code_verifier` is what `code_challenge` was made from (RFC 7636,
/// `S256`, the only method there is here), compared in constant time.
pub fn verify_pkce(code_challenge: &str, code_verifier: &str) -> bool {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;

    let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(code_verifier.as_bytes()));
    computed.as_bytes().ct_eq(code_challenge.as_bytes()).into()
}

/// Whether `value` can be a verifier: 43 to 128 unreserved characters (RFC 7636
/// section 4.1). A shorter one could be guessed from its challenge.
fn is_verifier(value: &str) -> bool {
    (43..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// Whether `value` can be an `S256` challenge: 32 bytes in base64url.
pub fn is_challenge(value: &str) -> bool {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .is_ok_and(|bytes| bytes.len() == 32)
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"test-secret-key-at-least-32-bytes-long!!";
    const BASE: &str = "https://site.example";

    /// A service with a pool nothing connects through.
    fn service(secret: &[u8]) -> OAuthService {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1:1/unused")
            .unwrap();
        OAuthService::new(pool, secret)
    }

    fn pair(oauth: &OAuthService) -> TokenResponse {
        oauth
            .token_pair(
                BASE,
                Uuid::now_v7(),
                Uuid::now_v7(),
                Uuid::now_v7(),
                "client",
                Scope::ContentWrite,
                chrono::Utc::now().timestamp(),
            )
            .unwrap()
    }

    #[tokio::test]
    async fn a_token_is_good_on_its_own_site_and_as_its_own_kind() {
        let oauth = service(SECRET);
        let tokens = pair(&oauth);
        let claims = oauth
            .verify(&tokens.access_token, BASE, TokenKind::Access)
            .unwrap();
        assert_eq!(claims.aud, "https://site.example/mcp");
        assert_eq!(claims.scope, "content:write");
        assert!(looks_like_token(&tokens.access_token));

        for (what, verified) in [
            (
                "another site",
                oauth.verify(
                    &tokens.access_token,
                    "https://other.example",
                    TokenKind::Access,
                ),
            ),
            (
                "a refresh token",
                oauth.verify(&tokens.refresh_token, BASE, TokenKind::Access),
            ),
            (
                "an access token",
                oauth.verify(&tokens.access_token, BASE, TokenKind::Refresh),
            ),
            (
                "another key",
                service(b"another-secret-key-at-least-32-bytes!!!!").verify(
                    &tokens.access_token,
                    BASE,
                    TokenKind::Access,
                ),
            ),
            (
                "not a token",
                oauth.verify("a.b.c", BASE, TokenKind::Access),
            ),
        ] {
            assert!(verified.is_none(), "{what} was accepted");
        }
    }

    #[tokio::test]
    async fn an_expired_token_is_refused_at_once() {
        let oauth = service(SECRET);
        let mut claims = oauth
            .verify(&pair(&oauth).access_token, BASE, TokenKind::Access)
            .unwrap();
        claims.exp = chrono::Utc::now().timestamp() - 1;
        let token = oauth.sign(&claims).unwrap();
        assert!(oauth.verify(&token, BASE, TokenKind::Access).is_none());
    }

    #[tokio::test]
    async fn a_token_from_before_families_is_refused() {
        let oauth = service(SECRET);
        let now = chrono::Utc::now().timestamp();
        let token = jsonwebtoken::encode(
            &Header::new(Algorithm::HS256),
            &serde_json::json!({
                "iss": BASE, "aud": resource_of(BASE), "sub": Uuid::now_v7(),
                "iat": now, "exp": now + 60, "jti": Uuid::now_v7(),
                "client_id": "client", "scope": "full", "token_type": "access",
            }),
            &EncodingKey::from_secret(SECRET),
        )
        .unwrap();
        assert!(oauth.verify(&token, BASE, TokenKind::Access).is_none());
    }

    #[test]
    fn a_grant_never_applies_its_own_writes() {
        for scope in SCOPES {
            let grant = grant_of(scope, chrono::Utc::now().timestamp() + 60);
            assert!(!grant.apply);
            assert_eq!(grant.ceiling(), Some(scope));
        }
    }

    #[test]
    fn the_widest_known_scope_is_what_was_asked_for() {
        assert_eq!(widest_scope("content:read full"), Some(Scope::Full));
        assert_eq!(
            widest_scope("openid content:write offline_access"),
            Some(Scope::ContentWrite)
        );
        assert_eq!(widest_scope("openid profile"), None);
        assert_eq!(widest_scope(""), None);
    }

    #[test]
    fn pkce_is_s256_and_nothing_else() {
        // RFC 7636 appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert!(verify_pkce(challenge, verifier));
        assert!(!verify_pkce(challenge, "wrong"));
        assert!(
            !verify_pkce(verifier, verifier),
            "a plain challenge is no challenge"
        );
        assert!(is_challenge(challenge));
        assert!(!is_challenge("short"));
        assert!(!is_challenge(""));
    }

    #[test]
    fn a_resource_must_be_this_site_s() {
        assert!(check_resource(BASE, None).is_ok());
        assert!(check_resource(BASE, Some("https://site.example/mcp")).is_ok());
        for other in ["https://site.example", "https://other.example/mcp"] {
            assert!(matches!(
                check_resource(BASE, Some(other)),
                Err(OAuthError::InvalidTarget)
            ));
        }
    }

    #[test]
    fn an_api_token_does_not_look_like_an_oauth_one() {
        assert!(looks_like_token("a.b.c"));
        assert!(!looks_like_token(&"ab12".repeat(16)));
        for value in ["", "a.b", "a.b.c.d", "a..c", "a.b c.d"] {
            assert!(!looks_like_token(value), "{value:?}");
        }
    }
}
