//! The shared page cache (B313): anonymous HTML the kernel already judges safe
//! to share (`middleware::edge_cache`), rendered once and served from Redis to
//! every server.
//!
//! Invalidation is by version, not by tag set: one hash, [`TAGS_KEY`], maps a
//! tag to a number that only grows. A stored entry remembers the number of each
//! of its tags at store time; a lookup compares them, so a purge is one
//! `HINCRBY` per tag however many pages carry the tag. [`PURGES_KEY`] counts
//! purges, so a render that began before a purge and finished after it is not
//! stored (see [`PageCache::store`]).

use std::sync::Arc;

use redis::Client as RedisClient;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;
use uuid::Uuid;

use crate::edge_cache::tags::SITE;
use crate::metrics::{CacheName, Metrics};
use crate::redis_conn::{BoundedRedis, SharedConnection};

/// Every key the page cache owns starts with this.
pub const KEY_PREFIX: &str = "page:v1:";
/// The hash mapping a tag to its version (missing means 0). Never expires.
pub const TAGS_KEY: &str = "page:v1:tags";
/// The field of [`TAGS_KEY`] holding the epoch: a random value written once
/// when the hash is created. An entry remembers the epoch it was stored under;
/// if the hash is lost (evicted, flushed) the epoch is gone or new, so every
/// surviving entry misses instead of reading its tags as version 0 again.
pub const EPOCH_FIELD: &str = "~epoch";
/// The counter of purges. Never expires.
pub const PURGES_KEY: &str = "page:v1:purges";

/// Bodies over this many bytes are never stored.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// A request whose path is longer is never looked up or stored.
pub const MAX_PATH_BYTES: usize = 2048;
/// A request whose query string is longer is never looked up or stored.
pub const MAX_QUERY_BYTES: usize = 1024;
/// A page carrying more tags than this is not stored (fail closed).
pub const MAX_TAGS: usize = 256;
/// The largest `PAGE_CACHE_TTL`, seconds.
pub const MAX_TTL_SECS: u64 = 86_400;

/// `PAGE_CACHE_TTL`: seconds a stored page lives; 0 (the default) is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PageCacheConfig {
    /// Seconds an entry lives, or 0 for off.
    pub ttl_secs: u64,
}

impl PageCacheConfig {
    /// Resolve from a settings lookup, refusing a value that cannot be right.
    pub(crate) fn from_lookup(lookup: crate::config::Lookup<'_>) -> anyhow::Result<Self> {
        use anyhow::Context;
        let ttl_secs: u64 = match lookup("PAGE_CACHE_TTL") {
            Some(raw) => raw
                .trim()
                .parse()
                .context("PAGE_CACHE_TTL must be a number of seconds, 0 to 86400")?,
            None => 0,
        };
        if ttl_secs > MAX_TTL_SECS {
            anyhow::bail!("PAGE_CACHE_TTL ({ttl_secs}) must be at most {MAX_TTL_SECS} seconds");
        }
        Ok(Self { ttl_secs })
    }

    /// Whether the page cache is on.
    pub const fn enabled(&self) -> bool {
        self.ttl_secs > 0
    }
}

/// The key of one entry: the SHA 256 of the tenant, scheme, host, path and raw
/// query, each length prefixed so no two inputs join to the same bytes.
/// `None` when the path or query is too long to be cached.
pub fn entry_key(tenant: Uuid, https: bool, host: &str, path: &str, query: &str) -> Option<String> {
    if path.len() > MAX_PATH_BYTES || query.len() > MAX_QUERY_BYTES {
        return None;
    }
    let mut hasher = Sha256::new();
    let host = host.to_ascii_lowercase();
    let scheme = if https { "https" } else { "http" };
    let tenant = tenant.to_string();
    for part in [tenant.as_str(), scheme, host.as_str(), path, query] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    Some(format!("{KEY_PREFIX}e:{}", hex::encode(hasher.finalize())))
}

/// What is stored for one page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Response status (always 200 today).
    pub status: u16,
    /// `Content-Type`.
    pub content_type: String,
    /// `Content-Language`, when the response had one.
    pub content_language: Option<String>,
    /// The body (only ever valid UTF 8).
    pub body: String,
    /// Tags the page was built from; always includes `site`.
    pub tags: Vec<String>,
    /// The version of each of `tags` at store time, in the same order.
    pub versions: Vec<u64>,
    /// The epoch of the version hash at store time.
    #[serde(default)]
    pub epoch: String,
    /// The page has a map, so a hit may load tiles from the tile server
    /// (`middleware::security_headers::MapPolicy`). An entry stored before
    /// maps reads as none.
    #[serde(default)]
    pub map: bool,
}

/// What a lookup found.
#[derive(Debug)]
pub enum Lookup {
    /// A current entry.
    Hit(Entry),
    /// Nothing usable. `purges` is the purge counter read with the lookup,
    /// carried to [`PageCache::store`]; `None` when Redis could not be read,
    /// in which case nothing will be stored either.
    Miss {
        /// The purge counter at lookup time.
        purges: Option<u64>,
    },
}

/// Delete a key only while it still holds the value that was read.
const DELETE_IF_SAME: &str = "if redis.call('GET', KEYS[1]) == ARGV[1] then \
return redis.call('DEL', KEYS[1]) end return 0";

/// A handle on the page cache's part of Redis.
#[derive(Clone)]
pub struct PageCache {
    redis: RedisClient,
    metrics: Arc<Metrics>,
    ttl_secs: u64,
}

impl PageCache {
    /// A handle with the given entry lifetime.
    pub fn new(redis: RedisClient, metrics: Arc<Metrics>, ttl_secs: u64) -> Self {
        Self {
            redis,
            metrics,
            ttl_secs,
        }
    }

    fn error(&self, what: &str, e: &dyn std::fmt::Display) {
        // A Redis error is a miss to the caller, never a failed request.
        warn!(error = %e, "page cache: {what}");
    }

    /// One `GET` of the entry (pipelined with the purge counter) and, for an
    /// entry found, one `HMGET` of its tags' versions: [`Self::read`], then
    /// [`LookupRead::check`].
    pub async fn lookup(&self, key: &str) -> Lookup {
        match self.read(key).await {
            Read::Miss { purges } => Lookup::Miss { purges },
            Read::Found(found) => found.check().await,
        }
    }

    /// The lookup's first call: the entry and the purge counter, in one
    /// pipeline. An entry found is checked by [`LookupRead::check`]; the
    /// differential test against the Lean model (B400s, `Event.lookup` and
    /// `Event.check`) runs other requests' steps between the two.
    pub async fn read<'a>(&'a self, key: &'a str) -> Read<'a> {
        let mut conn = match self.redis.bounded_connection().await {
            Ok(c) => c,
            Err(e) => {
                self.error("no connection for lookup", &e);
                self.metrics.count_cache(CacheName::Page, false);
                return Read::Miss { purges: None };
            }
        };
        let (raw, purges): (Option<String>, Option<u64>) = match redis::pipe()
            .get(key)
            .get(PURGES_KEY)
            .query_async(&mut conn)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                self.error("lookup failed", &e);
                self.metrics.count_cache(CacheName::Page, false);
                return Read::Miss { purges: None };
            }
        };
        let purges = purges.unwrap_or(0);
        let Some(raw) = raw else {
            self.metrics.count_cache(CacheName::Page, false);
            return Read::Miss {
                purges: Some(purges),
            };
        };
        let Some(entry) = super::value_start(&raw)
            .and_then(|start| serde_json::from_str::<Entry>(&raw[start..]).ok())
        else {
            self.metrics.count_cache(CacheName::Page, false);
            return Read::Miss {
                purges: Some(purges),
            };
        };
        if entry.tags.is_empty() || entry.tags.len() != entry.versions.len() {
            self.metrics.count_cache(CacheName::Page, false);
            return Read::Miss {
                purges: Some(purges),
            };
        }
        Read::Found(LookupRead {
            cache: self,
            conn,
            key,
            raw,
            entry,
            purges,
        })
    }

    /// Store a page rendered after a lookup that read `purges_at_lookup`:
    /// [`Self::prepare_store`], then [`PreparedStore::commit`].
    ///
    /// The tags' versions and the purge counter are read together, and the
    /// entry is stored only if no purge happened since the lookup: a render
    /// that began before a write and ended after the write's purge may hold
    /// the old content under the new versions. Returns whether it stored.
    #[allow(clippy::too_many_arguments)] // one flat call from the one caller
    pub async fn store(
        &self,
        key: &str,
        purges_at_lookup: u64,
        status: u16,
        content_type: &str,
        content_language: Option<&str>,
        body: String,
        tags: Vec<String>,
        map: bool,
    ) -> bool {
        match self
            .prepare_store(
                key,
                purges_at_lookup,
                status,
                content_type,
                content_language,
                body,
                tags,
                map,
            )
            .await
        {
            Some(prepared) => prepared.commit().await,
            None => false,
        }
    }

    /// The store's first call: the tags' versions and the purge counter, in
    /// one transaction, and the entry built from them; `None` when nothing is
    /// to be stored (a purge since the lookup, a limit passed, Redis
    /// unreadable). The differential test against the Lean model (B400s,
    /// `Event.store` and `Event.commit`) runs other requests' steps between
    /// this and [`PreparedStore::commit`].
    #[allow(clippy::too_many_arguments)] // the arguments of `store`, passed on
    pub async fn prepare_store<'a>(
        &'a self,
        key: &'a str,
        purges_at_lookup: u64,
        status: u16,
        content_type: &str,
        content_language: Option<&str>,
        body: String,
        tags: Vec<String>,
        map: bool,
    ) -> Option<PreparedStore<'a>> {
        if body.len() > MAX_BODY_BYTES || tags.is_empty() || tags.len() > MAX_TAGS {
            return None;
        }
        let mut conn = match self.redis.bounded_connection().await {
            Ok(c) => c,
            Err(e) => {
                self.error("no connection for store", &e);
                return None;
            }
        };
        let new_epoch = Uuid::new_v4().to_string();
        let (_, purges, versions): (i64, Option<u64>, Vec<Option<String>>) = match redis::pipe()
            .atomic()
            .cmd("HSETNX")
            .arg(TAGS_KEY)
            .arg(EPOCH_FIELD)
            .arg(&new_epoch)
            .get(PURGES_KEY)
            .cmd("HMGET")
            .arg(TAGS_KEY)
            .arg(&tags)
            .arg(EPOCH_FIELD)
            .query_async(&mut conn)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                self.error("version read before store failed", &e);
                return None;
            }
        };
        if purges.unwrap_or(0) != purges_at_lookup || versions.len() != tags.len() + 1 {
            return None;
        }
        let epoch = versions.last().cloned().flatten()?;
        let entry = Entry {
            status,
            content_type: content_type.to_string(),
            content_language: content_language.map(str::to_string),
            body,
            versions: versions[..tags.len()]
                .iter()
                .map(|v| v.as_deref().and_then(|v| v.parse().ok()).unwrap_or(0))
                .collect(),
            epoch,
            tags,
            map,
        };
        let mut stored = super::format_prefix().into_bytes();
        serde_json::to_writer(&mut stored, &entry).ok()?;
        Some(PreparedStore {
            cache: self,
            conn,
            key,
            stored,
        })
    }
}

/// What [`PageCache::read`] found.
// Returned once per lookup and moved straight into `check`; boxing the found
// entry would add an allocation to every lookup that finds one.
#[allow(clippy::large_enum_variant)]
pub enum Read<'a> {
    /// No usable entry, as [`Lookup::Miss`].
    Miss {
        /// The purge counter at lookup time, `None` when Redis could not be
        /// read.
        purges: Option<u64>,
    },
    /// An entry, whose versions are read next.
    Found(LookupRead<'a>),
}

/// An entry the lookup read, with the purge counter read beside it.
pub struct LookupRead<'a> {
    cache: &'a PageCache,
    conn: SharedConnection,
    key: &'a str,
    raw: String,
    entry: Entry,
    purges: u64,
}

impl LookupRead<'_> {
    /// The entry that was read.
    pub fn entry(&self) -> &Entry {
        &self.entry
    }

    /// The lookup's second call: one `HMGET` of the entry's tags' versions.
    /// A hit when every one is current under the current epoch; otherwise a
    /// miss, after deleting the entry if it is still the one that was read.
    pub async fn check(mut self) -> Lookup {
        let cache = self.cache;
        let current: Vec<Option<String>> = match redis::cmd("HMGET")
            .arg(TAGS_KEY)
            .arg(&self.entry.tags)
            .arg(EPOCH_FIELD)
            .query_async(&mut self.conn)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                cache.error("version lookup failed", &e);
                cache.metrics.count_cache(CacheName::Page, false);
                return Lookup::Miss { purges: None };
            }
        };
        let entry = self.entry;
        let fresh = current.len() == entry.versions.len() + 1
            && !entry.epoch.is_empty()
            && current.last().and_then(|e| e.as_deref()) == Some(entry.epoch.as_str())
            && current.iter().zip(&entry.versions).all(|(now, then)| {
                now.as_deref()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0)
                    == *then
            });
        if !fresh {
            // Delete only the entry that was read: a request that rendered
            // fresh in between has replaced it, and that one stays.
            let _: Result<i64, _> = redis::Script::new(DELETE_IF_SAME)
                .key(self.key)
                .arg(&self.raw)
                .invoke_async(&mut self.conn)
                .await;
            cache.metrics.count_cache(CacheName::Page, false);
            return Lookup::Miss {
                purges: Some(self.purges),
            };
        }
        cache.metrics.count_cache(CacheName::Page, true);
        Lookup::Hit(entry)
    }
}

/// An entry built by [`PageCache::prepare_store`], not yet written.
pub struct PreparedStore<'a> {
    cache: &'a PageCache,
    conn: SharedConnection,
    key: &'a str,
    stored: Vec<u8>,
}

impl PreparedStore<'_> {
    /// The store's second call: the `SET` of the entry, with its lifetime,
    /// unless a later release stored the key. Returns whether it was written.
    pub async fn commit(mut self) -> bool {
        // A page a later release stored stays: this one renders its own.
        match redis::Script::new(super::SET_UNLESS_LATER)
            .key(self.key)
            .arg(self.stored)
            .arg(self.cache.ttl_secs.max(1))
            .arg(super::VALUE_FORMAT)
            .invoke_async::<bool>(&mut self.conn)
            .await
        {
            Ok(false) => false,
            Ok(true) => {
                self.cache.metrics.count_cache_set(CacheName::Page);
                true
            }
            Err(e) => {
                self.cache.error("store failed", &e);
                false
            }
        }
    }
}

/// Invalidate `tags` (or, with `all`, everything: the `site` tag every stored
/// page carries): one `HINCRBY` per tag and one `INCR` of the purge counter,
/// in one transaction.
pub async fn invalidate(redis: &RedisClient, tags: &[String], all: bool) -> anyhow::Result<()> {
    let mut conn = redis.bounded_connection().await?;
    let mut pipe = redis::pipe();
    pipe.atomic();
    if all || tags.is_empty() {
        pipe.cmd("HINCRBY").arg(TAGS_KEY).arg(SITE).arg(1).ignore();
    }
    if !all {
        for tag in tags {
            pipe.cmd("HINCRBY").arg(TAGS_KEY).arg(tag).arg(1).ignore();
        }
    }
    pipe.cmd("INCR").arg(PURGES_KEY).ignore();
    pipe.query_async::<()>(&mut conn).await?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn the_setting_defaults_to_off() {
        let config = PageCacheConfig::from_lookup(&lookup(&[])).unwrap();
        assert_eq!(config.ttl_secs, 0);
        assert!(!config.enabled());
    }

    #[test]
    fn the_setting_reads_a_number_of_seconds() {
        let config = PageCacheConfig::from_lookup(&lookup(&[("PAGE_CACHE_TTL", " 300 ")])).unwrap();
        assert_eq!(config.ttl_secs, 300);
        assert!(config.enabled());
        assert!(PageCacheConfig::from_lookup(&lookup(&[("PAGE_CACHE_TTL", "86400")])).is_ok());
    }

    #[test]
    fn a_bad_setting_refuses_to_start_naming_the_variable() {
        for bad in ["abc", "-1", "", "86401", "1.5"] {
            let err = PageCacheConfig::from_lookup(&lookup(&[("PAGE_CACHE_TTL", bad)]))
                .expect_err(bad)
                .to_string();
            assert!(err.contains("PAGE_CACHE_TTL"), "{bad}: {err}");
        }
    }

    #[test]
    fn the_key_separates_every_part() {
        let t = Uuid::nil();
        let base = entry_key(t, false, "a.test", "/x", "").unwrap();
        assert!(base.starts_with(KEY_PREFIX));
        assert_eq!(base, entry_key(t, false, "A.TEST", "/x", "").unwrap());
        assert_ne!(base, entry_key(t, true, "a.test", "/x", "").unwrap());
        assert_ne!(base, entry_key(t, false, "b.test", "/x", "").unwrap());
        assert_ne!(base, entry_key(t, false, "a.test", "/y", "").unwrap());
        assert_ne!(base, entry_key(t, false, "a.test", "/x", "q=1").unwrap());
        assert_ne!(
            base,
            entry_key(Uuid::from_u128(1), false, "a.test", "/x", "").unwrap()
        );
    }

    #[test]
    fn the_key_is_unambiguous_across_part_boundaries() {
        let t = Uuid::nil();
        assert_ne!(
            entry_key(t, false, "a.test", "/x", "y").unwrap(),
            entry_key(t, false, "a.test", "/xy", "").unwrap()
        );
        assert_ne!(
            entry_key(t, false, "a.test", "/x?", "y").unwrap(),
            entry_key(t, false, "a.test", "/x", "?y").unwrap()
        );
    }

    #[test]
    fn a_long_path_or_query_has_no_key() {
        let t = Uuid::nil();
        let path = format!("/{}", "a".repeat(MAX_PATH_BYTES));
        assert!(entry_key(t, false, "h", &path, "").is_none());
        assert!(entry_key(t, false, "h", &path[..MAX_PATH_BYTES], "").is_some());
        let query = "q".repeat(MAX_QUERY_BYTES + 1);
        assert!(entry_key(t, false, "h", "/", &query).is_none());
        assert!(entry_key(t, false, "h", "/", &query[..MAX_QUERY_BYTES]).is_some());
    }

    #[test]
    fn an_entry_round_trips_through_json() {
        let entry = Entry {
            status: 200,
            content_type: "text/html; charset=utf-8".into(),
            content_language: Some("it".into()),
            body: "<p>ciao</p>".into(),
            tags: vec!["site".into(), "item:1".into()],
            versions: vec![0, 3],
            epoch: "e".into(),
            map: true,
        };
        let json = serde_json::to_string(&entry).unwrap();
        assert_eq!(serde_json::from_str::<Entry>(&json).unwrap(), entry);
    }

    /// An entry stored before maps has no `map`, and reads as a page without
    /// one.
    #[test]
    fn an_entry_from_before_maps_reads_as_no_map() {
        let json = r#"{"status":200,"content_type":"text/html","content_language":null,"body":"<p>x</p>","tags":["site"],"versions":[0],"epoch":"e"}"#;
        let entry: Entry = serde_json::from_str(json).unwrap();
        assert!(!entry.map);
    }
}
