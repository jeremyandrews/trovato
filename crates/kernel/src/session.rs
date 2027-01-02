//! Session management using Redis.
//!
//! The session cookie is the only cookie the kernel sets. CSRF tokens, the
//! "remember me" flag and the signed-in user all live inside the session, in
//! Redis, not in cookies of their own. So the session cookie's flags, set here,
//! are the flags of every cookie the kernel sends.
//!
//! # Two lifetimes
//!
//! The server keeps a session for [`DEFAULT_SESSION_EXPIRY_HOURS`] after the
//! last request that changed it, whoever it belongs to. The browser keeps the
//! cookie until it is closed, or, when the member ticked "Remember me"
//! ([`SESSION_REMEMBER_ME`]), for those same 24 hours, renewed on use.
//!
//! `tower-sessions` derives both from one setting: the expiry that gives the
//! store its limit also puts `Max-Age` on the cookie. So the cookie's is taken
//! off on the way out, by [`end_cookie_with_browser`] directly outside the
//! session layer, which learns whose cookie it is from
//! [`hand_session_outward`] directly inside it:
//!
//! ```text
//! .layer(from_fn(hand_session_outward))
//! .layer(session_layer)
//! .layer(from_fn(end_cookie_with_browser))
//! ```

use anyhow::{Context, Result};
use axum::extract::Request;
use axum::http::header::{Entry, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use fred::prelude::*;
use tower_sessions::cookie::SameSite;
use tower_sessions::cookie::time::Duration;
use tower_sessions::{Expiry, Session, SessionManagerLayer};
use tower_sessions_redis_store::RedisStore;

use crate::routes::auth::SESSION_REMEMBER_ME;

/// The session cookie's name: the only cookie the kernel sets, so this is
/// also the one name `edge_cache` middleware checks for to tell an anonymous
/// request from one that carries a session.
pub const SESSION_COOKIE_NAME: &str = "id";

/// How long the server keeps a session nobody uses (24 hours), and how long a
/// browser that is to be remembered keeps its cookie.
pub const DEFAULT_SESSION_EXPIRY_HOURS: i64 = 24;

/// Whether the session cookie carries `Secure` (`COOKIE_SECURE`).
///
/// Read once at startup. `always`, the default, is right for every site
/// served over HTTPS, directly or behind a TLS-terminating proxy. `never` is
/// for a site served over plain HTTP on a LAN or a development machine:
/// a browser drops a `Secure` cookie on plain HTTP (except on `localhost`),
/// so without it nobody can log in. It is refused at startup when `SITE_URL`
/// is `https://`, and logged as a warning whenever it is set.
///
/// There is no `auto`. The session layer's flags are fixed when it is built,
/// so a per-request choice would mean a second layer or rewriting the
/// attribute in `Set-Cookie`, and getting the scheme right behind a
/// proxy means trusting `X-Forwarded-Proto`. An explicit setting is simpler
/// and cannot be talked out of `Secure` by a header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CookieSecure {
    /// Every cookie is `Secure`. The default.
    #[default]
    Always,
    /// No cookie is `Secure`. Plain HTTP LAN or development sites only.
    Never,
}

impl CookieSecure {
    /// Parse `always` or `never` (case-insensitive). Empty is the default.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "always" | "" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            other => Err(format!(
                "`{other}` is not a cookie secure setting (always or never)"
            )),
        }
    }

    /// The setting's value, as `COOKIE_SECURE` spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    /// Whether cookies carry the `Secure` attribute.
    pub fn is_secure(self) -> bool {
        self == Self::Always
    }
}

/// Connect the session pool, without the task that renews its connection
/// ([`renew_connections`]).
pub async fn create_session_pool(redis_url: &str) -> Result<Pool> {
    let config = Config::from_url(redis_url).context("failed to parse Redis URL")?;

    // Reconnect after Redis restarts, forever, every half second, and give
    // up on a connect or a command after the same bounds every other kernel
    // Redis connection has (`redis_conn`), rather than wait on a connection
    // that is gone. Without a policy the pool never reconnects, and every
    // request that touches its session hangs from the restart on.
    //
    // A failover is covered by two more settings. A primary turned replica
    // answers a write READONLY, and one that is gone may never close the
    // connection: the first reconnects by fred's default list (the
    // `custom-reconnect-errors` feature), the second once a command has waited
    // `unresponsive.max_timeout`, or the connection would be kept while every
    // command on it timed out.
    let mut builder = Builder::from_config(config);
    builder
        .set_policy(ReconnectPolicy::new_constant(0, 500))
        .with_connection_config(|connection| {
            connection.connection_timeout = crate::redis_conn::REDIS_CONNECT_TIMEOUT;
            connection.unresponsive.max_timeout = Some(crate::redis_conn::REDIS_RESPONSE_TIMEOUT);
            connection.unresponsive.interval = std::time::Duration::from_secs(1);
        })
        .with_performance_config(|performance| {
            performance.default_command_timeout = crate::redis_conn::REDIS_RESPONSE_TIMEOUT;
        });
    let pool = builder
        .build_pool(1)
        .context("failed to create Redis pool")?;

    pool.init()
        .await
        .context("failed to connect to Redis for sessions")?;
    Ok(pool)
}

/// Replace the session pool's connection every `every`, for as long as the
/// runtime lives. Commands sent meanwhile wait for the new one.
///
/// The pool (`fred`) has neither a maximum lifetime nor an idle timeout of its
/// own. Renewing at [`crate::redis_conn::REDIS_IDLE_TIMEOUT`] gives it both: no
/// connection lives longer than that, so none is idle longer either.
pub async fn renew_connections(pool: Pool, every: std::time::Duration) {
    loop {
        tokio::time::sleep(every).await;
        if let Err(e) = pool.force_reconnection().await {
            // The reconnect policy goes on trying.
            tracing::warn!(error = %e, "could not renew the session store's Redis connection");
        }
    }
}

/// Create the session layer using Redis as the backend.
pub async fn create_session_layer(
    redis_url: &str,
    same_site: SameSite,
    cookie_secure: CookieSecure,
) -> Result<SessionManagerLayer<RedisStore<Pool>>> {
    let pool = create_session_pool(redis_url).await?;
    tokio::spawn(renew_connections(
        pool.clone(),
        crate::redis_conn::REDIS_IDLE_TIMEOUT,
    ));

    let store = RedisStore::new(pool);

    let session_layer = SessionManagerLayer::new(store)
        .with_name(SESSION_COOKIE_NAME)
        .with_secure(cookie_secure.is_secure()) // COOKIE_SECURE, default always
        .with_http_only(true) // Cookie not accessible via JavaScript
        .with_same_site(same_site)
        .with_expiry(Expiry::OnInactivity(Duration::hours(
            DEFAULT_SESSION_EXPIRY_HOURS,
        )));

    Ok(session_layer)
}

/// The request's session, on its response for [`end_cookie_with_browser`].
#[derive(Clone)]
struct AnsweredSession(Session);

/// Put a clone of the request's session on the response. Goes directly inside
/// the session layer, so the session is the one that layer saves and sends a
/// cookie for, not the one an API token request runs on
/// (`middleware::api_token`).
pub async fn hand_session_outward(request: Request, next: Next) -> Response {
    let session = request.extensions().get::<Session>().cloned();
    let mut response = next.run(request).await;
    if let Some(session) = session {
        response.extensions_mut().insert(AnsweredSession(session));
    }
    response
}

/// Take the lifetime off a session cookie on its way out, unless its member
/// asked to be remembered, so that the cookie ends when the browser closes.
/// Goes directly outside the session layer.
///
/// The session is read only when a cookie for it is really going out. The
/// session layer sends one only after it saved the session, so it is loaded
/// already and the read costs no request to Redis.
pub async fn end_cookie_with_browser(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let session = response.extensions_mut().remove::<AnsweredSession>();
    if !response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .any(is_session)
    {
        return response;
    }
    let remembered = match session {
        Some(AnsweredSession(session)) => session
            .get::<bool>(SESSION_REMEMBER_ME)
            .await
            .ok()
            .flatten()
            .unwrap_or(false),
        None => false,
    };
    if !remembered {
        drop_session_cookie_lifetime(response.headers_mut());
    }
    response
}

/// The value of the session cookie a `Set-Cookie` sets, or `None` when it is
/// for another cookie.
fn session_cookie_value(set_cookie: &HeaderValue) -> Option<&[u8]> {
    let pair = set_cookie.as_bytes().split(|b| *b == b';').next()?;
    let equals = pair.iter().position(|b| *b == b'=')?;
    (pair[..equals].trim_ascii() == SESSION_COOKIE_NAME.as_bytes())
        .then(|| pair[equals + 1..].trim_ascii())
}

/// Whether a `Set-Cookie` gives the browser a session, rather than taking one
/// away: signing out sends `id=; Max-Age=0`, which works only with its
/// lifetime.
fn is_session(set_cookie: &HeaderValue) -> bool {
    session_cookie_value(set_cookie).is_some_and(|value| !value.is_empty())
}

/// Remove `Max-Age` and `Expires` from the session cookie in `headers`, and
/// nothing else: every other byte, attribute and cookie stays as it was.
fn drop_session_cookie_lifetime(headers: &mut HeaderMap) {
    let Entry::Occupied(mut cookies) = headers.entry(SET_COOKIE) else {
        return;
    };
    for cookie in cookies.iter_mut().filter(|cookie| is_session(cookie)) {
        let kept: Vec<&[u8]> = cookie
            .as_bytes()
            .split(|b| *b == b';')
            .enumerate()
            .filter(|(at, part)| *at == 0 || !is_lifetime(part))
            .map(|(_, part)| part)
            .collect();
        // Parts of a valid value are one too, so this is never an error.
        if let Ok(shortened) = HeaderValue::from_bytes(&kept.join(&b';')) {
            *cookie = shortened;
        }
    }
}

/// Whether one part of a `Set-Cookie` is its `Max-Age` or its `Expires`.
fn is_lifetime(part: &[u8]) -> bool {
    let name = part
        .split(|b| *b == b'=')
        .next()
        .unwrap_or_default()
        .trim_ascii();
    name.eq_ignore_ascii_case(b"max-age") || name.eq_ignore_ascii_case(b"expires")
}

#[cfg(test)]
// Tests may unwrap: a failure is the report.
#[allow(clippy::unwrap_used)]
mod tests {
    /// What `drop_session_cookie_lifetime` leaves of these `Set-Cookie` lines.
    fn shortened(lines: &[&'static str]) -> Vec<String> {
        let mut headers = axum::http::HeaderMap::new();
        for line in lines {
            headers.append("set-cookie", axum::http::HeaderValue::from_static(line));
        }
        super::drop_session_cookie_lifetime(&mut headers);
        headers
            .get_all("set-cookie")
            .iter()
            .map(|value| value.to_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn a_session_cookie_loses_its_lifetime_and_nothing_else() {
        assert_eq!(
            shortened(&["id=abc; HttpOnly; SameSite=Strict; Secure; Path=/; Max-Age=86400"]),
            ["id=abc; HttpOnly; SameSite=Strict; Secure; Path=/"]
        );
        assert_eq!(
            shortened(&["id=abc;max-age=5; Path=/; EXPIRES=Sat, 02 Jan 2027 10:00:00 GMT; Secure"]),
            ["id=abc; Path=/; Secure"]
        );
        assert_eq!(shortened(&["id=abc; Path=/"]), ["id=abc; Path=/"]);
    }

    #[test]
    fn a_removal_and_another_cookie_keep_their_lifetime() {
        let lines = [
            "id=; Path=/; Max-Age=0; Expires=Fri, 02 Jan 2026 10:00:00 GMT",
            "idea=1; Max-Age=60",
            "other=id; Max-Age=60",
        ];
        assert_eq!(shortened(&lines), lines);
        // Beside a session cookie too, each in its place.
        assert_eq!(
            shortened(&["other=1; Max-Age=60", "id=abc; Max-Age=86400"]),
            ["other=1; Max-Age=60", "id=abc"]
        );
    }
}
