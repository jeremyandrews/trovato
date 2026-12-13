//! MCP sessions in Redis, so any instance serves any request.
//!
//! rmcp keeps a live session in the memory of the instance that opened it.
//! What it needs to rebuild one elsewhere is the client's `initialize`
//! parameters, which this store keeps under `mcp:session:<id>`. A request that
//! reaches an instance holding no such session finds the entry here and the
//! session is restored by replaying the handshake, so a load balancer needs no
//! stickiness. The entry holds no credential: who is calling is decided by the
//! token on each request.

use rmcp::transport::streamable_http_server::session::{
    SessionState, SessionStore, SessionStoreError,
};

use crate::redis_conn::BoundedRedis;

/// How long a session survives with no request: a day. Every request that
/// finds the session here renews it.
const SESSION_TTL_SECS: u64 = 24 * 60 * 60;

/// The Redis key of session `id`.
fn key(id: &str) -> String {
    format!("mcp:session:{id}")
}

/// [`SessionStore`] over the kernel's bounded Redis connection.
pub struct RedisSessionStore {
    redis: redis::Client,
}

impl RedisSessionStore {
    /// A store on `redis`.
    pub fn new(redis: redis::Client) -> Self {
        Self { redis }
    }
}

#[async_trait::async_trait]
impl SessionStore for RedisSessionStore {
    async fn load(&self, session_id: &str) -> Result<Option<SessionState>, SessionStoreError> {
        let mut conn = self.redis.bounded_connection().await?;
        let raw: Option<String> = redis::cmd("GETEX")
            .arg(key(session_id))
            .arg("EX")
            .arg(SESSION_TTL_SECS)
            .query_async(&mut conn)
            .await?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    async fn store(&self, session_id: &str, state: &SessionState) -> Result<(), SessionStoreError> {
        let mut conn = self.redis.bounded_connection().await?;
        let json = serde_json::to_string(state)?;
        redis::cmd("SET")
            .arg(key(session_id))
            .arg(json)
            .arg("EX")
            .arg(SESSION_TTL_SECS)
            .query_async::<()>(&mut conn)
            .await?;
        Ok(())
    }

    async fn delete(&self, session_id: &str) -> Result<(), SessionStoreError> {
        let mut conn = self.redis.bounded_connection().await?;
        redis::cmd("DEL")
            .arg(key(session_id))
            .query_async::<()>(&mut conn)
            .await?;
        Ok(())
    }
}
