//! The clients the authorization server knows (B419g).
//!
//! A client is known in one of three ways, and [`find`] answers for all of
//! them:
//!
//! - an administrator **configured** it (`oauth_client`, site configuration);
//! - it **registered itself** at `/oauth/register` (RFC 7591);
//! - it is known by its **metadata document**: its client id is an `https` URL
//!   and the document there describes it (Client ID Metadata Documents).
//!
//! The last two share `oauth_registered_client`, are always public (they hold no
//! secret, PKCE protects the code) and are each one site's own. What such a
//! client says about itself is its own claim: nothing here vouches for it.
//!
//! The redirect rules live here too ([`redirect_acceptable`],
//! [`redirect_matches`]), because the redirect address is what decides who
//! receives a code.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::debug;
use uuid::Uuid;

use crate::auth_scope::Scope;
use crate::models::SiteConfig;
use crate::state::AppState;
use crate::tenant_scope::write_tenant;

/// The site setting (`site_config`) that lets a client introduce itself, by
/// registering or by a metadata document: a boolean, on when absent. Turning it
/// off leaves the clients already known as they are.
pub const REGISTRATION_KEY: &str = "oauth_client_registration";

/// The most redirect addresses one client may have.
const MAX_REDIRECT_URIS: usize = 10;
/// The longest redirect address, and the longest client id.
const MAX_URI_LENGTH: usize = 2048;
/// The longest name kept of what a client calls itself, in characters.
const MAX_NAME_LENGTH: usize = 100;
/// The largest metadata document read.
const MAX_DOCUMENT_BYTES: usize = 64 * 1024;
/// How long a metadata document fetch may take: a person is waiting.
const DOCUMENT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a document is good for when its headers do not say, and the bounds
/// on what they may say, in seconds.
const DOCUMENT_AGE: i64 = 3600;
const DOCUMENT_AGE_MIN: i64 = 60;
const DOCUMENT_AGE_MAX: i64 = 86_400;
/// How long a client that introduced itself and holds no consent is kept after
/// its last use, in seconds (30 days).
const UNUSED_CLIENT_AGE: i64 = 30 * 86_400;
/// How many metadata documents one person may make the site fetch in an hour.
const DOCUMENTS_PER_HOUR: u32 = 20;

/// The grants there are, which every client that introduced itself may use.
const GRANTS: [&str; 2] = ["authorization_code", "refresh_token"];

/// How many client secrets are checked at once. Each check takes about 20 MB
/// and a core for tens of milliseconds, and a client's id is no secret.
static SECRET_CHECKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// How the site came to know a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    /// An administrator configured it.
    Configured,
    /// It registered itself.
    Dynamic,
    /// It is described by the document at its client id.
    MetadataDocument,
}

impl ClientKind {
    fn stored(name: &str) -> Self {
        match name {
            "metadata_document" => Self::MetadataDocument,
            _ => Self::Dynamic,
        }
    }
}

/// A client that may ask for a code.
#[derive(Debug, Clone)]
pub struct Client {
    /// What the client identifies itself with.
    pub client_id: String,
    /// What it is called: an administrator's word for a configured client, the
    /// client's own for any other.
    pub name: String,
    /// How the site knows it.
    pub kind: ClientKind,
    /// Where a code may be sent.
    pub redirect_uris: Vec<String>,
    /// The secret's hash; empty for a public client.
    secret_hash: String,
    /// The grants it may use.
    grant_types: Vec<String>,
    /// The scopes it may hold.
    scopes: ScopeLimit,
}

/// The scopes an administrator limits a configured client to.
#[derive(Debug, Clone)]
pub(super) struct ScopeLimit(Option<Vec<String>>);

impl ScopeLimit {
    /// No limit.
    const NONE: Self = Self(None);

    /// The limit the `scopes` column holds: an empty list is no limit, and
    /// anything but a list of names allows nothing.
    pub(super) fn stored(value: serde_json::Value) -> Self {
        match serde_json::from_value::<Vec<String>>(value) {
            Ok(names) if names.is_empty() => Self::NONE,
            Ok(names) => Self(Some(names)),
            Err(_) => Self(Some(Vec::new())),
        }
    }

    fn allows(&self, scope: Scope) -> bool {
        self.0
            .as_ref()
            .is_none_or(|names| names.iter().any(|name| name == scope.as_str()))
    }

    /// The widest allowed scope that is no wider than `scope`.
    pub(super) fn narrow(&self, scope: Scope) -> Option<Scope> {
        super::oauth::SCOPES
            .into_iter()
            .filter(|s| *s <= scope && self.allows(*s))
            .max()
    }
}

impl Client {
    /// Whether the client must prove itself with a secret.
    pub fn is_confidential(&self) -> bool {
        !self.secret_hash.is_empty()
    }

    /// Whether the client may use `grant`.
    pub fn supports_grant(&self, grant: &str) -> bool {
        self.grant_types.iter().any(|g| g == grant)
    }

    /// Whether the client may ever hold `scope`.
    pub fn may_hold(&self, scope: Scope) -> bool {
        self.scopes.allows(scope)
    }

    /// The widest scope the client may hold that is no wider than `scope`.
    pub fn narrow(&self, scope: Scope) -> Option<Scope> {
        self.scopes.narrow(scope)
    }

    /// Whether `secret` is the client's. A public client has none to check.
    ///
    /// The check runs off the async workers, a few at a time.
    ///
    /// # Errors
    ///
    /// When the check could not be run.
    pub async fn proves(&self, secret: &str) -> Result<bool> {
        use argon2::PasswordVerifier;
        if !self.is_confidential() {
            return Ok(true);
        }
        if secret.is_empty() {
            return Ok(false);
        }
        let permit = SECRET_CHECKS.acquire().await?;
        let (hash, secret) = (self.secret_hash.clone(), secret.to_string());
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            argon2::PasswordHash::new(&hash).is_ok_and(|hash| {
                argon2::Argon2::default()
                    .verify_password(secret.as_bytes(), &hash)
                    .is_ok()
            })
        })
        .await
        .context("a client secret check did not finish")
    }

    /// The registered redirect address `asked` stands for: the one it matches,
    /// or, when the client sent none, its only one. Never an address that is not
    /// acceptable, which a configured client's row may hold.
    pub fn redirect_for(&self, asked: Option<&str>) -> Option<String> {
        match asked {
            Some(asked) => self
                .redirect_uris
                .iter()
                .any(|registered| redirect_matches(registered, asked))
                .then(|| asked.to_string()),
            None => match self.redirect_uris.as_slice() {
                [only] if redirect_acceptable(only) => Some(only.clone()),
                _ => None,
            },
        }
    }
}

/// Whether the host of `url` is this machine's own.
fn is_loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
        None => false,
    }
}

/// `uri` as an address a code may be sent to: `https`, or `http` on the
/// person's own machine, with no fragment and no user in it.
fn parsed_redirect(uri: &str) -> Option<url::Url> {
    // The URL parser drops tabs and line breaks and trims spaces, so what it
    // read would not be what is compared and sent.
    if uri.len() > MAX_URI_LENGTH || !uri.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let url = url::Url::parse(uri).ok()?;
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url));
    (scheme_ok
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

/// Whether `uri` may be a client's redirect address at all.
pub fn redirect_acceptable(uri: &str) -> bool {
    parsed_redirect(uri).is_some()
}

/// Whether `uri` sends the person back to a program on their own machine.
pub fn redirect_is_loopback(uri: &str) -> bool {
    parsed_redirect(uri).is_some_and(|url| is_loopback(&url))
}

/// The host a person is shown for `uri`.
pub fn redirect_host(uri: &str) -> String {
    parsed_redirect(uri)
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_default()
}

/// Whether a code may be sent to `asked` for a client that registered
/// `registered`: the same string, except that the port of an `http` loopback
/// address may differ. A program on the person's machine takes whatever port is
/// free, so it cannot name it when it registers (RFC 8252 section 7.3, which
/// OAuth 2.1 requires the server to allow).
pub fn redirect_matches(registered: &str, asked: &str) -> bool {
    let (Some(mut known), Some(mut wanted)) = (parsed_redirect(registered), parsed_redirect(asked))
    else {
        return false;
    };
    if registered == asked {
        return true;
    }
    known.scheme() == "http"
        && known.set_port(None).is_ok()
        && wanted.set_port(None).is_ok()
        && known == wanted
}

/// `raw` as a name fit to show: control characters gone, spaces folded, cut to a
/// length. `None` when nothing is left.
fn display_name(raw: &str) -> Option<String> {
    let name = raw
        .split(|c: char| c.is_whitespace() || c.is_control() || is_invisible(c))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let name: String = name.chars().take(MAX_NAME_LENGTH).collect();
    (!name.is_empty()).then_some(name)
}

/// Characters that change how text around them reads without being seen: the
/// direction marks and the zero width ones.
fn is_invisible(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// The redirect addresses of `asked` that are acceptable, once each.
fn acceptable_redirects(asked: Vec<String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for uri in asked.into_iter().take(MAX_REDIRECT_URIS) {
        if redirect_acceptable(&uri) && !kept.contains(&uri) {
            kept.push(uri);
        }
    }
    kept
}

/// Whether a client may introduce itself to this site. A setting that cannot be
/// read refuses: the safe side.
pub async fn registration_open(state: &AppState) -> bool {
    match SiteConfig::get_for_tenant(state.db(), REGISTRATION_KEY, write_tenant()).await {
        Ok(value) => value.and_then(|v| v.as_bool()).unwrap_or(true),
        Err(e) => {
            tracing::error!(error = %e, "could not read the client registration setting");
            false
        }
    }
}

/// Let clients introduce themselves to this site, or not.
///
/// # Errors
///
/// When the setting cannot be written.
pub async fn set_registration_open(state: &AppState, open: bool) -> Result<()> {
    SiteConfig::set_for_tenant(
        state.db(),
        REGISTRATION_KEY,
        serde_json::Value::Bool(open),
        write_tenant(),
    )
    .await
}

/// What `/oauth/register` accepts (RFC 7591 section 2). Every field the server
/// decides for itself is ignored.
#[derive(Debug, Deserialize)]
pub struct RegistrationRequest {
    /// Where codes may be sent.
    #[serde(default)]
    redirect_uris: Vec<String>,
    /// What the client calls itself.
    #[serde(default)]
    client_name: Option<String>,
}

/// Register the client `request` describes on this site. `None` when it names no
/// acceptable redirect address.
///
/// A client may list addresses of several kinds and use one of them, so an
/// address that is not acceptable is left out, not a reason to refuse the
/// others; the answer says which were kept.
///
/// # Errors
///
/// When the row cannot be written.
pub async fn register(pool: &PgPool, request: RegistrationRequest) -> Result<Option<Client>> {
    let redirect_uris = acceptable_redirects(request.redirect_uris);
    let Some(first) = redirect_uris.first() else {
        return Ok(None);
    };
    let name = request
        .client_name
        .as_deref()
        .and_then(display_name)
        .unwrap_or_else(|| redirect_host(first));
    let client_id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO oauth_registered_client \
           (id, tenant_id, client_id, kind, name, redirect_uris, created, last_used) \
         VALUES ($1, $2, $3, 'dynamic', $4, $5, $6, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(write_tenant())
    .bind(&client_id)
    .bind(&name)
    .bind(serde_json::json!(redirect_uris))
    .bind(now)
    .execute(pool)
    .await
    .context("failed to store a registered client")?;
    Ok(Some(introduced(
        client_id,
        name,
        ClientKind::Dynamic,
        redirect_uris,
    )))
}

/// A client that introduced itself.
fn introduced(
    client_id: String,
    name: String,
    kind: ClientKind,
    redirect_uris: Vec<String>,
) -> Client {
    Client {
        client_id,
        name,
        kind,
        redirect_uris,
        secret_hash: String::new(),
        grant_types: GRANTS.map(str::to_string).to_vec(),
        scopes: ScopeLimit::NONE,
    }
}

/// The row of a client that introduced itself.
#[derive(sqlx::FromRow)]
struct RegisteredRow {
    client_id: String,
    kind: String,
    name: String,
    redirect_uris: serde_json::Value,
    fetch_after: Option<i64>,
    revoked: Option<i64>,
}

async fn registered(pool: &PgPool, client_id: &str) -> Result<Option<RegisteredRow>> {
    sqlx::query_as(
        "SELECT client_id, kind, name, redirect_uris, fetch_after, revoked \
         FROM oauth_registered_client WHERE tenant_id = $1 AND client_id = $2",
    )
    .bind(write_tenant())
    .bind(client_id)
    .fetch_optional(pool)
    .await
    .context("failed to look up a registered client")
}

/// The client `client_id`, when this site knows it and has not revoked it. Never
/// fetches anything.
///
/// # Errors
///
/// When a table cannot be read.
pub async fn find(pool: &PgPool, client_id: &str) -> Result<Option<Client>> {
    if client_id.is_empty() || client_id.len() > MAX_URI_LENGTH {
        return Ok(None);
    }
    if let Some(client) = configured(pool, client_id).await? {
        return Ok(Some(client));
    }
    Ok(registered(pool, client_id)
        .await?
        .filter(|row| row.revoked.is_none())
        .map(RegisteredRow::into_client))
}

impl RegisteredRow {
    fn into_client(self) -> Client {
        introduced(
            self.client_id,
            self.name,
            ClientKind::stored(&self.kind),
            strings(self.redirect_uris),
        )
    }
}

/// The strings of a JSON array; none when it is not one.
fn strings(value: serde_json::Value) -> Vec<String> {
    serde_json::from_value(value).unwrap_or_default()
}

/// The client an administrator configured as `client_id`.
async fn configured(pool: &PgPool, client_id: &str) -> Result<Option<Client>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        client_id: String,
        client_secret_hash: String,
        name: String,
        redirect_uris: serde_json::Value,
        grant_types: serde_json::Value,
        scopes: serde_json::Value,
    }
    let row: Option<Row> = sqlx::query_as(
        "SELECT client_id, client_secret_hash, name, redirect_uris, grant_types, scopes \
         FROM oauth_client WHERE client_id = $1",
    )
    .bind(client_id)
    .fetch_optional(pool)
    .await
    .context("failed to look up a configured client")?;
    Ok(row.map(|row| Client {
        client_id: row.client_id,
        name: row.name,
        kind: ClientKind::Configured,
        redirect_uris: strings(row.redirect_uris),
        secret_hash: row.client_secret_hash,
        grant_types: strings(row.grant_types),
        scopes: ScopeLimit::stored(row.scopes),
    }))
}

/// Who asks a person for a code.
#[derive(Debug)]
pub enum Asking {
    /// This client.
    Known(Client),
    /// Nobody who may ask: unknown, revoked, or a document that cannot be read
    /// or describes another client.
    Nobody,
    /// Not looked up: the person had the site fetch too many documents.
    TooMany,
}

impl From<Option<Client>> for Asking {
    fn from(client: Option<Client>) -> Self {
        client.map_or(Self::Nobody, Self::Known)
    }
}

/// The client asking `user_id`, who is signed in, for a code: [`find`], and for a
/// client known by its metadata document the document itself, fetched when it is
/// new or its time is up. A fetch is something one person can cause only so
/// often, and a stranger never.
///
/// # Errors
///
/// When a table cannot be read or written.
pub async fn find_or_fetch(state: &AppState, user_id: Uuid, client_id: &str) -> Result<Asking> {
    let pool = state.db();
    if client_id.is_empty() || client_id.len() > MAX_URI_LENGTH {
        return Ok(Asking::Nobody);
    }
    if let Some(client) = configured(pool, client_id).await? {
        return Ok(Asking::Known(client));
    }
    let known = registered(pool, client_id).await?;
    let now = chrono::Utc::now().timestamp();
    match &known {
        Some(row) if row.revoked.is_some() => return Ok(Asking::Nobody),
        Some(row) if row.fetch_after.is_none_or(|at| at > now) => {
            return Ok(known.map(RegisteredRow::into_client).into());
        }
        // A site that takes no new clients still reads the document of one it
        // knows: that is how the client changes its addresses.
        None if !registration_open(state).await => return Ok(Asking::Nobody),
        _ => {}
    }
    let Some(url) = document_url(client_id) else {
        return Ok(Asking::Nobody);
    };
    let who = format!("{}:{user_id}", write_tenant());
    let hour = Duration::from_secs(3600);
    if state
        .rate_limiter()
        .check_limit("oauth_document", &who, DOCUMENTS_PER_HOUR, hour)
        .await
        .is_err()
    {
        return Ok(Asking::TooMany);
    }
    let (document, age) = match fetch_document(url).await {
        Ok(fetched) => fetched,
        Err(e) => {
            debug!(error = %e, "a client metadata document was not usable");
            return Ok(Asking::Nobody);
        }
    };
    let Some((name, redirect_uris)) = document.accepted_for(client_id) else {
        debug!("a client metadata document does not describe its client");
        return Ok(Asking::Nobody);
    };
    let revoked: Option<i64> = sqlx::query_scalar(
        "INSERT INTO oauth_registered_client \
           (id, tenant_id, client_id, kind, name, redirect_uris, created, last_used, fetch_after) \
         VALUES ($1, $2, $3, 'metadata_document', $4, $5, $6, $6, $7) \
         ON CONFLICT (tenant_id, client_id) DO UPDATE \
           SET name = EXCLUDED.name, redirect_uris = EXCLUDED.redirect_uris, \
               fetch_after = EXCLUDED.fetch_after \
         RETURNING revoked",
    )
    .bind(Uuid::now_v7())
    .bind(write_tenant())
    .bind(client_id)
    .bind(&name)
    .bind(serde_json::json!(redirect_uris))
    .bind(now)
    .bind(now + age)
    .fetch_one(pool)
    .await
    .context("failed to store a client's metadata document")?;
    // Revoked by an administrator while the document was being fetched.
    Ok(revoked
        .is_none()
        .then(|| {
            introduced(
                client_id.to_string(),
                name,
                ClientKind::MetadataDocument,
                redirect_uris,
            )
        })
        .into())
}

/// `client_id` as the address of a metadata document: `https`, with a path, and
/// nothing a second reading could take differently.
fn document_url(client_id: &str) -> Option<url::Url> {
    if !client_id.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let url = url::Url::parse(client_id).ok()?;
    let secure =
        url.scheme() == "https" || crate::host::http::loopback_allowed_for_tests(client_id);
    (secure
        && url.as_str() == client_id
        && url.path() != "/"
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

/// A client metadata document, the fields the site reads.
#[derive(Debug, Deserialize)]
struct ClientDocument {
    client_id: String,
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    redirect_uris: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

impl ClientDocument {
    /// The name and redirect addresses, when the document says it is
    /// `client_id`'s and the client can use a server that takes no proof of a
    /// public client but PKCE.
    fn accepted_for(self, client_id: &str) -> Option<(String, Vec<String>)> {
        let public = match &self.token_endpoint_auth_methods_supported {
            Some(methods) => methods.iter().any(|m| m == "none"),
            None => self
                .token_endpoint_auth_method
                .as_deref()
                .is_none_or(|m| m == "none"),
        };
        if self.client_id != client_id || !public {
            return None;
        }
        let redirect_uris = acceptable_redirects(self.redirect_uris);
        let first = redirect_uris.first()?;
        let name = self
            .client_name
            .as_deref()
            .and_then(display_name)
            .unwrap_or_else(|| redirect_host(first));
        Some((name, redirect_uris))
    }
}

/// Read the document at `url`, and for how many seconds it is good.
///
/// The address is a stranger's choice, so this goes through the same fence as a
/// plugin's outbound request (no private address, by name or by what the name
/// resolves to), follows no redirect, and stops at a size and a time.
async fn fetch_document(url: url::Url) -> Result<(ClientDocument, i64)> {
    ensure!(
        crate::host::http::outbound_url_allowed(&url),
        "the address is not one the site may reach"
    );
    let client = crate::host::http::hardened_outbound_builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(DOCUMENT_TIMEOUT)
        .user_agent("Trovato OAuth client metadata")
        .build()?;
    let mut response = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await?;
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "the document answered {}",
        response.status()
    );
    let age = document_age(
        response
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
    );
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len() + chunk.len() <= MAX_DOCUMENT_BYTES,
            "the document is too large"
        );
        body.extend_from_slice(&chunk);
    }
    Ok((serde_json::from_slice(&body)?, age))
}

/// The seconds a document answered with `cache_control` is good for.
fn document_age(cache_control: Option<&str>) -> i64 {
    let directives = cache_control.unwrap_or_default().to_ascii_lowercase();
    let mut age = DOCUMENT_AGE;
    for directive in directives.split(',').map(str::trim) {
        if directive == "no-store" || directive == "no-cache" {
            return DOCUMENT_AGE_MIN;
        }
        if let Some(seconds) = directive
            .strip_prefix("max-age=")
            .and_then(|s| s.trim_matches('"').parse::<i64>().ok())
        {
            age = seconds;
        }
    }
    age.clamp(DOCUMENT_AGE_MIN, DOCUMENT_AGE_MAX)
}

/// A client that introduced itself, as an administrator sees it.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ClientSummary {
    /// The row, which names it on the admin pages.
    pub id: Uuid,
    /// What it identifies itself with.
    pub client_id: String,
    /// `dynamic` or `metadata_document`.
    pub kind: String,
    /// What it calls itself.
    pub name: String,
    /// Where codes may be sent.
    pub redirect_uris: serde_json::Value,
    /// When the site first knew it.
    pub created: i64,
    /// When it last got a token.
    pub last_used: i64,
    /// When it was revoked, if it was.
    pub revoked: Option<i64>,
    /// How many people have consented to it.
    pub people: i64,
}

/// The clients that introduced themselves to this site, the most recently used
/// first: `limit` of them from `offset`, and how many there are. With `like`, an
/// `ILIKE` pattern, only those whose name, client id or redirect address matches.
///
/// # Errors
///
/// When the tables cannot be read.
pub async fn list(
    pool: &PgPool,
    like: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<ClientSummary>, i64)> {
    let total = sqlx::query_scalar(
        "SELECT COUNT(*) FROM oauth_registered_client r WHERE r.tenant_id = $1 \
           AND ($2::text IS NULL OR r.name ILIKE $2 OR r.client_id ILIKE $2 \
                OR r.redirect_uris::text ILIKE $2)",
    )
    .bind(write_tenant())
    .bind(like)
    .fetch_one(pool)
    .await
    .context("failed to count the registered clients")?;
    let clients = sqlx::query_as(
        "SELECT r.id, r.client_id, r.kind, r.name, r.redirect_uris, r.created, r.last_used, \
                r.revoked, \
                (SELECT COUNT(*) FROM oauth_consent c \
                 WHERE c.tenant_id = r.tenant_id AND c.client_id = r.client_id) AS people \
         FROM oauth_registered_client r WHERE r.tenant_id = $1 \
           AND ($2::text IS NULL OR r.name ILIKE $2 OR r.client_id ILIKE $2 \
                OR r.redirect_uris::text ILIKE $2) \
         ORDER BY r.last_used DESC, r.id DESC LIMIT $3 OFFSET $4",
    )
    .bind(write_tenant())
    .bind(like)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
    .context("failed to list the registered clients")?;
    Ok((clients, total))
}

/// One client that introduced itself to this site.
///
/// # Errors
///
/// When the tables cannot be read.
pub async fn summary(pool: &PgPool, id: Uuid) -> Result<Option<ClientSummary>> {
    sqlx::query_as(
        "SELECT r.id, r.client_id, r.kind, r.name, r.redirect_uris, r.created, r.last_used, \
                r.revoked, \
                (SELECT COUNT(*) FROM oauth_consent c \
                 WHERE c.tenant_id = r.tenant_id AND c.client_id = r.client_id) AS people \
         FROM oauth_registered_client r WHERE r.tenant_id = $1 AND r.id = $2",
    )
    .bind(write_tenant())
    .bind(id)
    .fetch_optional(pool)
    .await
    .context("failed to read a registered client")
}

/// A configured client, as an administrator sees it.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ConfiguredSummary {
    /// What it identifies itself with.
    pub client_id: String,
    /// What the administrator called it.
    pub name: String,
    /// Where codes may be sent.
    pub redirect_uris: serde_json::Value,
}

/// The clients an administrator configured. They are the install's, so a hosted
/// site's own pages do not list them.
///
/// # Errors
///
/// When the table cannot be read.
pub async fn list_configured(pool: &PgPool) -> Result<Vec<ConfiguredSummary>> {
    sqlx::query_as(
        "SELECT client_id, name, redirect_uris FROM oauth_client ORDER BY name, client_id",
    )
    .fetch_all(pool)
    .await
    .context("failed to list the configured clients")
}

/// Revoke the client `id`, as `actor`: it may ask for nothing more, and every consent given
/// to it, with every token under it, goes. The number of consents that went, or
/// `None` when this site has no such client that is not revoked already.
///
/// # Errors
///
/// When a write fails; then nothing changed.
pub async fn revoke(state: &AppState, id: Uuid, actor: Uuid) -> Result<Option<usize>> {
    let mut tx = state.db().begin().await?;
    let client_id: Option<String> = sqlx::query_scalar(
        "UPDATE oauth_registered_client SET revoked = $3 \
         WHERE tenant_id = $1 AND id = $2 AND revoked IS NULL RETURNING client_id",
    )
    .bind(write_tenant())
    .bind(id)
    .bind(chrono::Utc::now().timestamp())
    .fetch_optional(&mut *tx)
    .await
    .context("failed to revoke a client")?;
    let Some(client_id) = client_id else {
        return Ok(None);
    };
    let people: Vec<Uuid> = sqlx::query_scalar(
        "DELETE FROM oauth_consent WHERE tenant_id = $1 AND client_id = $2 RETURNING user_id",
    )
    .bind(write_tenant())
    .bind(&client_id)
    .fetch_all(&mut *tx)
    .await
    .context("failed to end a client's consents")?;
    state
        .audit_trail()
        .security_all_in(
            &mut tx,
            people
                .iter()
                .map(|user| {
                    super::oauth::revoked_event(*user, &client_id, Some(actor), "client_revoked")
                })
                .collect::<Vec<_>>(),
        )
        .await?;
    tx.commit().await?;
    Ok(Some(people.len()))
}

/// Remove, on every site, the clients that introduced themselves and then came to
/// nothing: no consent, and no use for 30 days. A revoked client stays, so that a
/// document's client cannot come back by being fetched again.
///
/// # Errors
///
/// When the delete fails.
pub(super) async fn sweep(pool: &PgPool, now: i64) -> Result<u64> {
    Ok(sqlx::query(
        "DELETE FROM oauth_registered_client r \
         WHERE r.revoked IS NULL AND r.last_used < $1 \
           AND NOT EXISTS (SELECT 1 FROM oauth_consent c \
                           WHERE c.tenant_id = r.tenant_id AND c.client_id = r.client_id)",
    )
    .bind(now - UNUSED_CLIENT_AGE)
    .execute(pool)
    .await
    .context("failed to remove unused clients")?
    .rows_affected())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_code_goes_only_to_https_or_the_person_s_own_machine() {
        for uri in [
            "https://claude.ai/api/mcp/auth_callback",
            "https://client.example:8443/cb?tenant=1",
            "http://localhost/callback",
            "http://localhost:3118/callback",
            "http://127.0.0.1:0/",
            "http://[::1]:9000/cb",
        ] {
            assert!(redirect_acceptable(uri), "{uri}");
        }
        for uri in [
            "",
            "/callback",
            "http://client.example/cb",
            "http://localhost.evil.example/cb",
            "http://127.0.0.2/cb",
            "cursor://callback",
            "javascript:alert(1)",
            "data:text/html,x",
            "https://user@client.example/cb",
            "https://user:pass@client.example/cb",
            "https://client.example/cb#x",
            "https://client.example/\ncb",
            " https://client.example/cb",
            "https://client.example/c b",
        ] {
            assert!(!redirect_acceptable(uri), "{uri:?}");
        }
    }

    #[test]
    fn only_a_loopback_port_may_differ() {
        for (registered, asked) in [
            ("https://a.example/cb", "https://a.example/cb"),
            (
                "http://localhost/callback",
                "http://localhost:51234/callback",
            ),
            ("http://127.0.0.1:1/cb?x=1", "http://127.0.0.1:2/cb?x=1"),
            ("http://[::1]/cb", "http://[::1]:7/cb"),
        ] {
            assert!(redirect_matches(registered, asked), "{registered} {asked}");
        }
        for (registered, asked) in [
            ("https://a.example/cb", "https://a.example/cb/"),
            ("https://a.example/cb", "https://A.example/cb"),
            ("https://a.example/cb", "https://a.example:443/cb"),
            ("https://a.example/cb", "https://a.example:8443/cb"),
            ("https://a.example/cb", "https://a.example/cb?x"),
            ("https://localhost/cb", "https://localhost:1/cb"),
            ("http://localhost/cb", "http://127.0.0.1/cb"),
            ("http://127.0.0.1/cb", "http://127.0.0.1:9/cb2"),
            ("http://127.0.0.1/cb", "http://127.0.0.1:9/cb?x=1"),
            ("http://127.0.0.1/cb", "https://127.0.0.1/cb"),
            // Registered before the rules, or by hand: still never sent to.
            ("http://a.example/cb", "http://a.example/cb"),
        ] {
            assert!(!redirect_matches(registered, asked), "{registered} {asked}");
        }
    }

    #[test]
    fn a_configured_scope_list_limits_and_a_broken_one_allows_nothing() {
        let narrow = |value: serde_json::Value, scope| ScopeLimit::stored(value).narrow(scope);
        assert_eq!(
            narrow(serde_json::json!([]), Scope::Full),
            Some(Scope::Full)
        );
        assert_eq!(
            narrow(serde_json::json!(["content:read"]), Scope::Full),
            Some(Scope::ContentRead)
        );
        assert_eq!(
            narrow(serde_json::json!(["full"]), Scope::ContentWrite),
            None
        );
        for broken in [
            serde_json::json!({}),
            serde_json::json!("full"),
            serde_json::json!([1]),
            serde_json::Value::Null,
        ] {
            assert_eq!(narrow(broken.clone(), Scope::Full), None, "{broken}");
        }
    }

    #[test]
    fn a_name_is_shown_without_what_would_disguise_it() {
        assert_eq!(display_name("  My \n App ").as_deref(), Some("My App"));
        assert_eq!(
            display_name("Cla\u{200b}ude \u{202e}evil").as_deref(),
            Some("Cla ude evil")
        );
        assert_eq!(display_name("\u{200b} \t"), None);
        assert_eq!(
            display_name(&"x".repeat(500)).unwrap().chars().count(),
            MAX_NAME_LENGTH
        );
    }

    #[test]
    fn a_document_address_is_https_with_a_path() {
        assert!(document_url("https://client.example/oauth.json").is_some());
        for id in [
            "http://client.example/oauth.json",
            "https://client.example/",
            "https://client.example",
            "https://user@client.example/oauth.json",
            "https://client.example/oauth.json#x",
            "https://client.example/a/../oauth.json",
            "0f8fad5b-d9cb-469f-a165-70867728950e",
        ] {
            assert!(document_url(id).is_none(), "{id}");
        }
    }

    #[test]
    fn a_document_speaks_only_for_its_own_address() {
        let id = "https://client.example/oauth.json";
        let document = |extra: serde_json::Value| {
            let mut value = serde_json::json!({
                "client_id": id,
                "client_name": "Doc",
                "redirect_uris": ["https://client.example/cb", "app://cb"],
            });
            value
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value::<ClientDocument>(value).unwrap()
        };
        let (name, uris) = document(serde_json::json!({})).accepted_for(id).unwrap();
        assert_eq!(name, "Doc");
        assert_eq!(uris, ["https://client.example/cb"]);
        // A client that prefers a key but can do without one.
        assert!(
            document(serde_json::json!({
                "token_endpoint_auth_method": "private_key_jwt",
                "token_endpoint_auth_methods_supported": ["none", "private_key_jwt"],
            }))
            .accepted_for(id)
            .is_some()
        );
        for refused in [
            serde_json::json!({"client_id": "https://client.example/other.json"}),
            serde_json::json!({"token_endpoint_auth_method": "private_key_jwt"}),
            serde_json::json!({"redirect_uris": ["app://cb"]}),
        ] {
            assert!(
                document(refused.clone()).accepted_for(id).is_none(),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_document_is_kept_for_as_long_as_it_says_within_bounds() {
        assert_eq!(document_age(None), DOCUMENT_AGE);
        assert_eq!(document_age(Some("public, max-age=600")), 600);
        assert_eq!(document_age(Some("max-age=1")), DOCUMENT_AGE_MIN);
        assert_eq!(document_age(Some("max-age=99999999")), DOCUMENT_AGE_MAX);
        assert_eq!(document_age(Some("no-store")), DOCUMENT_AGE_MIN);
        assert_eq!(document_age(Some("nonsense")), DOCUMENT_AGE);
    }
}
