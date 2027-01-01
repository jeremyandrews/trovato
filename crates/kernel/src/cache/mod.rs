//! The shared cache: values in Redis, with tag-based invalidation.
//!
//! There is no in-process tier. Every server reads the same Redis, so a value
//! invalidated by one server is gone for all of them at once.

pub(crate) mod drop_entries;
pub mod generation;
pub mod page;
pub(crate) mod reload;
pub mod site_share;

use crate::redis_conn::BoundedRedis;
use std::sync::Arc;

use redis::AsyncCommands;
use redis::Client as RedisClient;
use tracing::{Instrument, debug, warn};

use crate::metrics::{CacheName, Metrics};
use generation::CacheKind;

/// Default TTL for a cached value (5 minutes).
const DEFAULT_TTL_SECS: u64 = 300;

/// The format of every value [`CacheLayer`] and [`page::PageCache`] store,
/// written before the value as `v{N}:`. Raise it when a cached encoding changes
/// in a way the release before would misread: each release then meets the
/// other's entries as misses, and an older one never replaces a newer one's
/// (`docs/design/upgrades-and-probes.md`, "Shared state across releases").
pub const VALUE_FORMAT: u32 = 1;

/// What a stored value starts with.
pub(crate) fn format_prefix() -> String {
    format!("v{VALUE_FORMAT}:")
}

/// Where the value starts in `stored`, or `None` when it is in another format.
/// A value with no prefix was stored before formats were numbered: format 1.
pub(crate) fn value_start(stored: &str) -> Option<usize> {
    let (format, start) = stored
        .strip_prefix('v')
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(n, _)| Some((n.parse::<u32>().ok()?, n.len() + 2)))
        .unwrap_or((1, 0));
    if format == VALUE_FORMAT {
        Some(start)
    } else {
        debug!(format, "cache entry in another release's format: a miss");
        None
    }
}

/// The value `stored` holds: all of it when `versioned` is false, else what
/// follows the prefix when it is in this release's format.
fn read(stored: Option<String>, versioned: bool) -> Option<String> {
    let mut stored = stored?;
    if !versioned {
        return Some(stored);
    }
    let start = value_start(&stored)?;
    stored.replace_range(..start, "");
    Some(stored)
}

/// Set `KEYS[1]` to `ARGV[1]` for `ARGV[2]` seconds unless it holds a value in
/// a format later than `ARGV[3]`. Returns whether it set. Reads only the
/// prefix, so a large entry is not copied.
pub(crate) const SET_UNLESS_LATER: &str = r#"
local format = tonumber(string.match(redis.call("GETRANGE", KEYS[1], 0, 11), "^v(%d+):"))
if format and format > tonumber(ARGV[3]) then
    return 0
end
redis.call("SET", KEYS[1], ARGV[1], "EX", ARGV[2])
return 1
"#;

/// Clear `kinds` on every running server, from a process that runs none: the
/// one invalidation path of the command line. `trovato cache clear` is this
/// and nothing else; every other command that writes behind the servers'
/// backs (`config import`, `plugin ...`, `user ...`, `generate`) ends with it.
///
/// Bumps each kind's generation ([`generation`]), waits for Redis to answer,
/// then waits [`generation::SETTLE`], so that by the time it returns every
/// running server has read the new counters and cleared those caches: the
/// request after the command reads the database, not a copy one poll from
/// being dropped. Clearing [`CacheKind::SiteConfig`] also drops the search
/// settings' copy in the shared tier ([`crate::search::settings::SETTINGS_CACHE_KEY`]): the one value read
/// from `site_config` that is held in Redis rather than in a server's memory,
/// so no generation reaches it and it would otherwise wait out its TTL.
pub async fn clear_everywhere(redis: &RedisClient, kinds: &[CacheKind]) -> anyhow::Result<()> {
    // Every stored page too (B313): `site` is a tag each of them carries.
    page::invalidate(redis, &page::Purge::everything()).await?;
    generation::bump_now(redis, kinds).await?;
    if kinds.contains(&CacheKind::SiteConfig) {
        let mut conn = redis.bounded_connection().await?;
        conn.del::<_, ()>(crate::search::settings::SETTINGS_CACHE_KEY)
            .await?;
    }
    tokio::time::sleep(generation::SETTLE).await;
    // Again after every server has settled: a page rendered from a value read
    // before a server saw the generation bump was stored under the first
    // increment's versions, and this one evicts it.
    page::invalidate(redis, &page::Purge::everything()).await?;
    Ok(())
}

/// The shared cache layer.
#[derive(Clone)]
pub struct CacheLayer {
    inner: Arc<CacheLayerInner>,
}

struct CacheLayerInner {
    /// Redis client.
    redis: RedisClient,

    /// Counts hits and misses (the `layer_l2` cache label).
    metrics: Arc<Metrics>,
}

impl CacheLayer {
    /// Create a new cache layer.
    pub fn new(redis: RedisClient, metrics: Arc<Metrics>) -> Self {
        Self {
            inner: Arc::new(CacheLayerInner { redis, metrics }),
        }
    }

    /// Get a value from cache. A value in another release's format is a miss.
    pub async fn get(&self, key: &str) -> Option<String> {
        self.get_one(key, true).await
    }

    /// Get a value stored by [`Self::set_plain`].
    pub async fn get_plain(&self, key: &str) -> Option<String> {
        self.get_one(key, false).await
    }

    async fn get_one(&self, key: &str, versioned: bool) -> Option<String> {
        let span = cache_span("cache.get", key);
        let found = self
            .get_inner(key, versioned)
            .instrument(span.clone())
            .await;
        span.record("cache.hit", found.is_some());
        found
    }

    async fn get_inner(&self, key: &str, versioned: bool) -> Option<String> {
        let metrics = &self.inner.metrics;
        // A Redis that cannot be reached answers nothing, which is a miss to
        // the caller and is counted as one.
        let mut conn = match self.inner.redis.bounded_connection().await {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "failed to get Redis connection for cache");
                metrics.count_cache(CacheName::LayerL2, false);
                return None;
            }
        };

        let stored = conn.get::<_, Option<String>>(key).await.ok().flatten();
        metrics.cache_lookup(CacheName::LayerL2, read(stored, versioned))
    }

    /// Get several values in one round trip, in the order of `keys`. A key
    /// with no value, or a Redis that cannot be reached, answers `None`, and
    /// so does a value in another release's format.
    pub async fn get_many(&self, keys: &[String]) -> Vec<Option<String>> {
        self.get_several(keys, true).await
    }

    /// [`Self::get_many`] of values stored by [`Self::set_plain`].
    pub async fn get_many_plain(&self, keys: &[String]) -> Vec<Option<String>> {
        self.get_several(keys, false).await
    }

    async fn get_several(&self, keys: &[String], versioned: bool) -> Vec<Option<String>> {
        if keys.is_empty() {
            return Vec::new();
        }
        let span = cache_span("cache.get_many", keys.first().map_or("", String::as_str));
        let found = self.get_many_inner(keys, versioned).instrument(span).await;
        found.unwrap_or_else(|| vec![None; keys.len()])
    }

    async fn get_many_inner(
        &self,
        keys: &[String],
        versioned: bool,
    ) -> Option<Vec<Option<String>>> {
        let metrics = &self.inner.metrics;
        let mut conn = match self.inner.redis.bounded_connection().await {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "failed to get Redis connection for cache");
                for _ in keys {
                    metrics.count_cache(CacheName::LayerL2, false);
                }
                return None;
            }
        };
        let values: Vec<Option<String>> =
            match redis::cmd("MGET").arg(keys).query_async(&mut conn).await {
                Ok(v) => v,
                Err(e) => {
                    warn!(error = %e, "failed to read cache values from Redis");
                    Vec::new()
                }
            };
        if values.len() != keys.len() {
            for _ in keys {
                metrics.count_cache(CacheName::LayerL2, false);
            }
            return None;
        }
        Some(
            values
                .into_iter()
                .map(|v| metrics.cache_lookup(CacheName::LayerL2, read(v, versioned)))
                .collect(),
        )
    }

    /// Set a value in cache with TTL and tags, unless the key holds a value in
    /// a later release's format.
    pub async fn set(&self, key: &str, value: &str, ttl_secs: u64, tags: &[&str]) {
        let mut stored = format_prefix();
        stored.push_str(value);
        self.set_inner(key, &stored, true, ttl_secs, tags)
            .instrument(cache_span("cache.set", key))
            .await;
    }

    /// Set a value with no encoding of the kernel's to number, as given: a
    /// plugin's own string, or an epoch that only has to differ from the last.
    /// It is written whatever the key holds, so a signal from one release is
    /// never dropped by the other.
    pub async fn set_plain(&self, key: &str, value: &str, ttl_secs: u64, tags: &[&str]) {
        self.set_inner(key, value, false, ttl_secs, tags)
            .instrument(cache_span("cache.set", key))
            .await;
    }

    async fn set_inner(
        &self,
        key: &str,
        value: &str,
        versioned: bool,
        ttl_secs: u64,
        tags: &[&str],
    ) {
        let Ok(mut conn) = self.inner.redis.bounded_connection().await else {
            warn!("failed to get Redis connection for cache set");
            return;
        };

        let ttl = if ttl_secs > 0 {
            ttl_secs
        } else {
            DEFAULT_TTL_SECS
        };

        let stored = if versioned {
            redis::Script::new(SET_UNLESS_LATER)
                .key(key)
                .arg(value)
                .arg(ttl)
                .arg(VALUE_FORMAT)
                .invoke_async::<bool>(&mut conn)
                .await
        } else {
            conn.set_ex::<_, _, ()>(key, value, ttl)
                .await
                .map(|()| true)
        };
        match stored {
            Ok(true) => {}
            Ok(false) => {
                debug!(key = %key, "cache entry in a later release's format kept");
                return;
            }
            Err(e) => {
                warn!(error = %e, key = %key, "failed to set cache value in Redis");
                return;
            }
        }
        self.inner.metrics.count_cache_set(CacheName::LayerL2);

        // Register key with each tag
        for tag in tags {
            let tag_key = format!("tag:{tag}");
            if let Err(e) = conn.sadd::<_, _, ()>(&tag_key, key).await {
                warn!(error = %e, tag = %tag, "failed to register cache key with tag");
            }
        }

        debug!(key = %key, tags = ?tags, ttl = %ttl, "cache set");
    }

    /// Invalidate a single cache key.
    pub async fn invalidate(&self, key: &str) {
        self.invalidate_inner(key)
            .instrument(cache_span("cache.invalidate", key))
            .await;
    }

    async fn invalidate_inner(&self, key: &str) {
        let Ok(mut conn) = self.inner.redis.bounded_connection().await else {
            warn!("failed to get Redis connection for cache invalidate");
            return;
        };

        if let Err(e) = conn.del::<_, ()>(key).await {
            warn!(error = %e, key = %key, "failed to delete cache key from Redis");
        }

        debug!(key = %key, "cache invalidated");
    }

    /// Invalidate all cache keys associated with a tag.
    ///
    /// Uses Lua script for atomic operation.
    pub async fn invalidate_tag(&self, tag: &str) {
        self.invalidate_tag_inner(tag)
            .instrument(cache_span("cache.invalidate_tag", tag))
            .await;
    }

    async fn invalidate_tag_inner(&self, tag: &str) {
        let tag_key = format!("tag:{tag}");

        let Ok(mut conn) = self.inner.redis.bounded_connection().await else {
            warn!("failed to get Redis connection for tag invalidation");
            return;
        };

        // Use Lua script for atomic Redis invalidation
        let script = redis::Script::new(INVALIDATE_TAG_SCRIPT);
        match script.key(&tag_key).invoke_async::<usize>(&mut conn).await {
            Ok(count) => debug!(tag = %tag, keys_invalidated = %count, "tag invalidated"),
            Err(e) => warn!(error = %e, tag = %tag, "failed to invalidate tag in Redis"),
        }
    }

    /// Generate a stage-scoped cache key.
    ///
    /// Live stage uses bare keys for maximum cache hit rates.
    /// Non-live stages use prefixed keys to isolate preview data.
    pub fn stage_key(key: &str, stage_id: Option<uuid::Uuid>) -> String {
        match stage_id {
            None => key.to_string(),
            Some(st) if st == crate::models::stage::LIVE_STAGE_ID => key.to_string(),
            Some(st) => format!("st:{st}:{key}"),
        }
    }

    /// Generate a tenant-and-stage-scoped cache key.
    ///
    /// Default tenant uses the same format as `stage_key` for backward
    /// compatibility (no tenant prefix). Non-default tenants get
    /// `t:{tenant_id}:st:{stage_id}:{key}` or `t:{tenant_id}:{key}` for live stage.
    pub fn tenant_stage_key(
        key: &str,
        tenant_id: Option<uuid::Uuid>,
        stage_id: Option<uuid::Uuid>,
    ) -> String {
        let stage_part = Self::stage_key(key, stage_id);

        match tenant_id {
            None => stage_part,
            Some(t) if t == crate::models::tenant::DEFAULT_TENANT_ID => stage_part,
            Some(t) => format!("t:{t}:{stage_part}"),
        }
    }

    /// Invalidate all cache keys for a stage.
    ///
    /// Used when publishing a stage to live.
    pub async fn invalidate_stage(&self, stage_id: uuid::Uuid) {
        if stage_id == crate::models::stage::LIVE_STAGE_ID {
            warn!("attempted to invalidate live stage cache - ignoring");
            return;
        }

        let pattern = format!("st:{stage_id}:*");

        let Ok(mut conn) = self.inner.redis.bounded_connection().await else {
            warn!("failed to get Redis connection for stage invalidation");
            return;
        };

        // Use SCAN to find and delete all matching keys
        let mut cursor = 0u64;
        let mut total_deleted = 0usize;

        loop {
            let (next_cursor, keys): (u64, Vec<String>) = match redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(&pattern)
                .arg("COUNT")
                .arg(100)
                .query_async(&mut conn)
                .await
            {
                Ok(result) => result,
                Err(e) => {
                    warn!(error = %e, "SCAN failed during stage invalidation");
                    break;
                }
            };

            if !keys.is_empty() {
                // Delete from Redis
                if let Err(e) = conn.del::<_, ()>(&keys).await {
                    warn!(error = %e, "failed to delete stage keys from Redis");
                }

                total_deleted += keys.len();
            }

            cursor = next_cursor;
            if cursor == 0 {
                break;
            }
        }

        debug!(stage_id = %stage_id, keys_deleted = %total_deleted, "stage cache invalidated");
    }

    /// Get cache statistics (for monitoring), read from Redis.
    ///
    /// `redis_keys` is `None` when Redis cannot be reached.
    pub async fn stats(&self) -> CacheStats {
        let redis_keys = match self.inner.redis.bounded_connection().await {
            Ok(mut conn) => redis::cmd("DBSIZE")
                .query_async::<u64>(&mut conn)
                .await
                .ok(),
            Err(_) => None,
        };
        CacheStats { redis_keys }
    }
}

/// The span of one Redis cache call: its operation and the key's bin, never
/// the key itself.
fn cache_span(operation: &'static str, key: &str) -> tracing::Span {
    tracing::trace_span!(
        target: crate::telemetry::TARGET,
        "cache",
        otel.name = operation,
        cache.tier = "redis",
        cache.bin = crate::telemetry::cache_bin(key),
        cache.hit = tracing::field::Empty,
    )
}

/// Cache statistics.
#[derive(Debug, Clone)]
pub struct CacheStats {
    /// Number of keys in the Redis database the cache uses (which also holds
    /// sessions, locks and queues), or `None` if Redis was unreachable.
    pub redis_keys: Option<u64>,
}

/// Lua script for atomic tag invalidation.
///
/// Gets all keys in the tag set, deletes them, then deletes the tag set.
const INVALIDATE_TAG_SCRIPT: &str = r#"
local keys = redis.call("SMEMBERS", KEYS[1])
if #keys > 0 then
    redis.call("DEL", unpack(keys))
end
redis.call("DEL", KEYS[1])
return #keys
"#;

impl std::fmt::Debug for CacheLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CacheLayer").finish()
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_stage_key_live() {
        assert_eq!(CacheLayer::stage_key("item:123", None), "item:123");
        assert_eq!(
            CacheLayer::stage_key("item:123", Some(crate::models::stage::LIVE_STAGE_ID)),
            "item:123"
        );
    }

    #[test]
    fn test_stage_key_non_live() {
        let preview = uuid::Uuid::now_v7();
        assert_eq!(
            CacheLayer::stage_key("item:123", Some(preview)),
            format!("st:{preview}:item:123")
        );
    }

    #[tokio::test]
    async fn test_cache_layer_creation() {
        // This test requires Redis, so we just verify the struct can be created
        // In a real test environment, we'd use a mock or test Redis instance
        let client = RedisClient::open(trovato_test_utils::env::redis_url()).unwrap();
        let cache = CacheLayer::new(client, Default::default());

        // With no Redis the count is simply absent; it never panics.
        let _ = cache.stats().await;
    }
}
