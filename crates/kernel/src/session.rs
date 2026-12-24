//! Session management using Redis.
//!
//! The session cookie is the only cookie the kernel sets. CSRF tokens, the
//! "remember me" flag and the signed-in user all live inside the session, in
//! Redis, not in cookies of their own. So the session cookie's flags, set here,
//! are the flags of every cookie the kernel sends.

use anyhow::{Context, Result};
use fred::prelude::*;
use tower_sessions::cookie::SameSite;
use tower_sessions::cookie::time::Duration;
use tower_sessions::{Expiry, SessionManagerLayer};
use tower_sessions_redis_store::RedisStore;

/// The session cookie's name: the only cookie the kernel sets, so this is
/// also the one name `edge_cache` middleware checks for to tell an anonymous
/// request from one that carries a session.
pub const SESSION_COOKIE_NAME: &str = "id";

/// Default session expiry (24 hours).
pub const DEFAULT_SESSION_EXPIRY_HOURS: i64 = 24;

/// Extended session expiry for "remember me" (30 days).
#[allow(dead_code)]
pub const REMEMBER_ME_SESSION_EXPIRY_DAYS: i64 = 30;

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
/// so a per-request choice would mean a second layer or rewriting
/// `Set-Cookie` on every response, and getting the scheme right behind a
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
