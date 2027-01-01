//! The shared page cache (B313): anonymous HTML the kernel already judges safe
//! to share (`middleware::edge_cache`), rendered once and served from Redis to
//! every server.
//!
//! Invalidation is by version, not by tag set: one hash, [`TAGS_KEY`], maps a
//! tag to a number that only grows. A stored entry remembers the number of each
//! of its fields at store time; a lookup compares them, so a purge is one
//! `HINCRBY` per tag however many pages carry the tag.
//!
//! Every tag is scoped to its site (B644): a page of a site is checked against
//! each of its tags in the site's form, which a write on that site purges, and
//! as it is, which a write whose effect crosses sites purges
//! (`edge_cache::tags::scoped`). The purge counters are scoped the same way,
//! one per site ([`site_purges_key`]) and one for every site
//! ([`NETWORK_PURGES_KEY`]), so a render that began before a purge of its site,
//! or of every site, and finished after it is not stored (see
//! [`PageCache::store`]), and one site's purge refuses no other site's store.
//!
//! No page is stored while Redis is near full ([`MemoryGauge`]): the sessions
//! in the same Redis must never be refused a write.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use redis::Client as RedisClient;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;
use uuid::Uuid;

use crate::edge_cache::tags::{self, SITE};
use crate::metrics::{CacheName, Metrics};
use crate::redis_conn::{BoundedRedis, SharedConnection};

/// Every key the page cache owns starts with this. `v2` since B644: an entry
/// of `v1` carries unscoped tags and one purge counter, and is never read.
pub const KEY_PREFIX: &str = "page:v2:";
/// The hash mapping a field (a tag in its site or network form) to its
/// version (missing means 0). Never expires.
pub const TAGS_KEY: &str = "page:v2:tags";
/// The field of [`TAGS_KEY`] holding the epoch: a random value written once
/// when the hash is created. An entry remembers the epoch it was stored under;
/// if the hash is lost (evicted, flushed) the epoch is gone or new, so every
/// surviving entry misses instead of reading its tags as version 0 again.
pub const EPOCH_FIELD: &str = "~epoch";
/// The counter of purges that reach every site. Never expires.
pub const NETWORK_PURGES_KEY: &str = "page:v2:purges:net";

/// The counter of purges of the site `site` alone. Never expires.
pub fn site_purges_key(site: Uuid) -> String {
    format!("{KEY_PREFIX}purges:{site}")
}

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
/// `PAGE_CACHE_TTL` when it is not set (B644): the page cache is on.
pub const DEFAULT_TTL_SECS: u64 = 300;

/// Pages are not stored while Redis uses this share of its `maxmemory` or
/// more, in percent.
pub const MEMORY_CEILING_PERCENT: u64 = 75;
/// With no `maxmemory` (0), pages are not stored while Redis uses this many
/// bytes or more.
pub const UNBOUNDED_CEILING_BYTES: u64 = 512 * 1024 * 1024;
/// How often a server reads Redis's memory figure, at most.
pub const MEMORY_READ_INTERVAL: Duration = Duration::from_secs(5);

/// `PAGE_CACHE_TTL`: seconds a stored page lives; 0 is off, and the setting
/// unset is [`DEFAULT_TTL_SECS`] ([`Self::from_lookup`]). The struct's own
/// `Default` is off, for a configuration built in code.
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
            None => DEFAULT_TTL_SECS,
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

/// The fields of [`TAGS_KEY`] a page of `site` built from `tags` is checked
/// against: each tag in its site form and as it is
/// ([`tags::scoped`]), in a fixed order.
pub fn entry_fields(site: Uuid, tags: &[String]) -> Vec<String> {
    tags::scoped(site, tags).into_iter().collect()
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
    /// Tags the page was built from, as the render recorded them; always
    /// includes `site`. A hit records them again, for the edge cache layer.
    pub tags: Vec<String>,
    /// The fields of [`TAGS_KEY`] the entry is checked against: the tags in
    /// both forms for the entry's site ([`entry_fields`]).
    pub fields: Vec<String>,
    /// The version of each of `fields` at store time, in the same order.
    pub versions: Vec<u64>,
    /// The epoch of the version hash at store time.
    pub epoch: String,
    /// The page has a map, so a hit may load tiles from the tile server
    /// (`middleware::security_headers::MapPolicy`).
    #[serde(default)]
    pub map: bool,
}

/// The two purge counters a page of one site depends on: its site's and the
/// one of every site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Purges {
    /// [`site_purges_key`] of the page's site.
    pub site: u64,
    /// [`NETWORK_PURGES_KEY`].
    pub network: u64,
}

/// What a lookup found.
#[derive(Debug)]
pub enum Lookup {
    /// A current entry.
    Hit(Entry),
    /// Nothing usable. `purges` is the purge counters read with the lookup,
    /// carried to [`PageCache::store`]; `None` when Redis could not be read,
    /// in which case nothing will be stored either.
    Miss {
        /// The purge counters at lookup time.
        purges: Option<Purges>,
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

    /// One `GET` of the entry (pipelined with the purge counters of `site`
    /// and of every site) and, for an entry found, one `HMGET` of its
    /// fields' versions: [`Self::read`], then [`LookupRead::check`].
    pub async fn lookup(&self, key: &str, site: Uuid) -> Lookup {
        match self.read(key, site).await {
            Read::Miss { purges } => Lookup::Miss { purges },
            Read::Found(found) => found.check().await,
        }
    }

    /// The lookup's first call: the entry and the purge counters, in one
    /// pipeline. An entry found is checked by [`LookupRead::check`]; the
    /// differential test against the Lean model (B400s, `Event.lookup` and
    /// `Event.check`) runs other requests' steps between the two.
    pub async fn read<'a>(&'a self, key: &'a str, site: Uuid) -> Read<'a> {
        let mut conn = match self.redis.bounded_connection().await {
            Ok(c) => c,
            Err(e) => {
                self.error("no connection for lookup", &e);
                self.metrics.count_cache(CacheName::Page, false);
                return Read::Miss { purges: None };
            }
        };
        let (raw, site_purges, network_purges): (Option<String>, Option<u64>, Option<u64>) =
            match redis::pipe()
                .get(key)
                .get(site_purges_key(site))
                .get(NETWORK_PURGES_KEY)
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
        let purges = Purges {
            site: site_purges.unwrap_or(0),
            network: network_purges.unwrap_or(0),
        };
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
        if entry.fields.is_empty() || entry.fields.len() != entry.versions.len() {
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

    /// Store a page of `site` rendered after a lookup that read
    /// `purges_at_lookup`: [`Self::prepare_store`], then
    /// [`PreparedStore::commit`].
    ///
    /// The fields' versions and the purge counters are read together, and
    /// the entry is stored only if no purge of its site, or of every site,
    /// happened since the lookup: a render that began before a write and
    /// ended after the write's purge may hold the old content under the new
    /// versions. Returns whether it stored.
    #[allow(clippy::too_many_arguments)] // one flat call from the one caller
    pub async fn store(
        &self,
        key: &str,
        site: Uuid,
        purges_at_lookup: Purges,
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
                site,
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

    /// The store's first call: the fields' versions and the purge counters,
    /// in one transaction, and the entry built from them; `None` when nothing
    /// is to be stored (a purge since the lookup, a limit passed, Redis
    /// unreadable). The differential test against the Lean model (B400s,
    /// `Event.store` and `Event.commit`) runs other requests' steps between
    /// this and [`PreparedStore::commit`].
    #[allow(clippy::too_many_arguments)] // the arguments of `store`, passed on
    pub async fn prepare_store<'a>(
        &'a self,
        key: &'a str,
        site: Uuid,
        purges_at_lookup: Purges,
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
        let fields = entry_fields(site, &tags);
        let mut conn = match self.redis.bounded_connection().await {
            Ok(c) => c,
            Err(e) => {
                self.error("no connection for store", &e);
                return None;
            }
        };
        let new_epoch = Uuid::new_v4().to_string();
        type Read = (i64, Option<u64>, Option<u64>, Vec<Option<String>>);
        let (_, site_purges, network_purges, versions): Read = match redis::pipe()
            .atomic()
            .cmd("HSETNX")
            .arg(TAGS_KEY)
            .arg(EPOCH_FIELD)
            .arg(&new_epoch)
            .get(site_purges_key(site))
            .get(NETWORK_PURGES_KEY)
            .cmd("HMGET")
            .arg(TAGS_KEY)
            .arg(&fields)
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
        let purges = Purges {
            site: site_purges.unwrap_or(0),
            network: network_purges.unwrap_or(0),
        };
        if purges != purges_at_lookup || versions.len() != fields.len() + 1 {
            return None;
        }
        let epoch = versions.last().cloned().flatten()?;
        let entry = Entry {
            status,
            content_type: content_type.to_string(),
            content_language: content_language.map(str::to_string),
            body,
            versions: versions[..fields.len()]
                .iter()
                .map(|v| v.as_deref().and_then(|v| v.parse().ok()).unwrap_or(0))
                .collect(),
            fields,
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
        /// The purge counters at lookup time, `None` when Redis could not be
        /// read.
        purges: Option<Purges>,
    },
    /// An entry, whose versions are read next.
    Found(LookupRead<'a>),
}

/// An entry the lookup read, with the purge counters read beside it.
pub struct LookupRead<'a> {
    cache: &'a PageCache,
    conn: SharedConnection,
    key: &'a str,
    raw: String,
    entry: Entry,
    purges: Purges,
}

impl LookupRead<'_> {
    /// The entry that was read.
    pub fn entry(&self) -> &Entry {
        &self.entry
    }

    /// The lookup's second call: one `HMGET` of the entry's fields' versions.
    /// A hit when every one is current under the current epoch; otherwise a
    /// miss, after deleting the entry if it is still the one that was read.
    pub async fn check(mut self) -> Lookup {
        let cache = self.cache;
        let current: Vec<Option<String>> = match redis::cmd("HMGET")
            .arg(TAGS_KEY)
            .arg(&self.entry.fields)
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

/// One drain's purge, as [`invalidate`] applies it: the fields to raise
/// (tags already in the form their write's scope names), the sites whose
/// purge counter to raise, whether to raise the counter of every site, and
/// whether everything of every site is purged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Purge {
    /// Fields of [`TAGS_KEY`] to raise by one.
    pub tags: Vec<String>,
    /// Sites whose [`site_purges_key`] to raise.
    pub sites: Vec<Uuid>,
    /// Raise [`NETWORK_PURGES_KEY`].
    pub network: bool,
    /// Everything of every site: the `site` tag in its network form, which
    /// every stored page carries, and [`NETWORK_PURGES_KEY`].
    pub all: bool,
}

impl Purge {
    /// Everything of every site: what `cache::clear_everywhere` applies.
    pub fn everything() -> Self {
        Self {
            all: true,
            network: true,
            ..Self::default()
        }
    }
}

/// Invalidate what `purge` names: one `HINCRBY` per field and one `INCR` per
/// purge counter, in one transaction.
pub async fn invalidate(redis: &RedisClient, purge: &Purge) -> anyhow::Result<()> {
    let mut conn = redis.bounded_connection().await?;
    let mut pipe = redis::pipe();
    pipe.atomic();
    if purge.all {
        pipe.cmd("HINCRBY").arg(TAGS_KEY).arg(SITE).arg(1).ignore();
    } else {
        for tag in &purge.tags {
            pipe.cmd("HINCRBY").arg(TAGS_KEY).arg(tag).arg(1).ignore();
        }
    }
    if purge.all || purge.network {
        pipe.cmd("INCR").arg(NETWORK_PURGES_KEY).ignore();
    }
    if !purge.all {
        for site in &purge.sites {
            pipe.cmd("INCR").arg(site_purges_key(*site)).ignore();
        }
    }
    pipe.query_async::<()>(&mut conn).await?;
    Ok(())
}

/// What Redis reported of its memory: `used_memory` and `maxmemory` (0 for
/// none), in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryReading {
    /// `used_memory`.
    pub used: u64,
    /// `maxmemory`, 0 when Redis has none.
    pub maxmemory: u64,
}

/// Whether a page may be stored at `reading`: under
/// [`MEMORY_CEILING_PERCENT`] of `maxmemory`, or with none under
/// [`UNBOUNDED_CEILING_BYTES`]. A figure that could not be read stores
/// nothing.
pub fn below_ceiling(reading: Option<MemoryReading>) -> bool {
    match reading {
        None => false,
        Some(r) if r.maxmemory == 0 => r.used < UNBOUNDED_CEILING_BYTES,
        Some(r) => {
            u128::from(r.used) * 100 < u128::from(r.maxmemory) * u128::from(MEMORY_CEILING_PERCENT)
        }
    }
}

/// `used_memory` and `maxmemory` from the text `INFO memory` answers.
pub fn parse_memory_info(info: &str) -> Option<MemoryReading> {
    let field = |name: &str| {
        info.lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix(':'))
            .and_then(|v| v.trim().parse::<u64>().ok())
    };
    Some(MemoryReading {
        used: field("used_memory")?,
        maxmemory: field("maxmemory")?,
    })
}

/// One server's view of whether Redis has room for pages (B644): the memory
/// figure, read at most once every [`MEMORY_READ_INTERVAL`] on the store
/// path, never on a hit. Storing stops at the ceiling ([`below_ceiling`]) and
/// resumes below it, with one warning each way; serving stored pages goes on.
#[derive(Default)]
pub struct MemoryGauge {
    inner: Mutex<GaugeState>,
    refreshing: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct GaugeState {
    read_at: Option<Instant>,
    allows: bool,
    /// Storing was refused at the last reading, for the one warning each way.
    stopped: bool,
    /// A reading a test set, in place of Redis's.
    forced: Option<Option<MemoryReading>>,
}

impl MemoryGauge {
    /// A gauge that has read nothing yet: it reads on the first store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a page may be stored now. Reads Redis's figure when the last
    /// reading is older than [`MEMORY_READ_INTERVAL`]; while another request
    /// reads it, answers from the last reading (none yet stores nothing).
    pub async fn allows_store(&self, redis: &RedisClient) -> bool {
        {
            let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(forced) = state.forced {
                drop(state);
                return self.record(below_ceiling(forced), forced);
            }
            if state
                .read_at
                .is_some_and(|at| at.elapsed() < MEMORY_READ_INTERVAL)
            {
                return state.allows;
            }
        }
        let Ok(_refreshing) = self.refreshing.try_lock() else {
            return self.inner.lock().unwrap_or_else(|e| e.into_inner()).allows;
        };
        let reading = read_memory(redis).await;
        self.record(below_ceiling(reading), reading)
    }

    fn record(&self, allows: bool, reading: Option<MemoryReading>) -> bool {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.read_at = Some(Instant::now());
        state.allows = allows;
        if !allows && !state.stopped {
            state.stopped = true;
            warn!(
                used = reading.map(|r| r.used),
                maxmemory = reading.map(|r| r.maxmemory),
                "page cache: Redis is at its memory ceiling, or its memory could not be read; \
                 no page is stored until it is below"
            );
        } else if allows && state.stopped {
            state.stopped = false;
            warn!(
                used = reading.map(|r| r.used),
                maxmemory = reading.map(|r| r.maxmemory),
                "page cache: Redis is below its memory ceiling again; pages are stored"
            );
        }
        allows
    }

    /// Act on `reading` in place of Redis's figure, or (`None`) on a figure
    /// that could not be read: for a test, which may not change the shared
    /// Redis's `maxmemory`.
    #[doc(hidden)]
    pub fn set_reading_for_test(&self, reading: Option<MemoryReading>) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).forced = Some(reading);
    }
}

async fn read_memory(redis: &RedisClient) -> Option<MemoryReading> {
    let mut conn = match redis.bounded_connection().await {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, "page cache: no connection to read Redis's memory");
            return None;
        }
    };
    match redis::cmd("INFO")
        .arg("memory")
        .query_async::<String>(&mut conn)
        .await
    {
        Ok(info) => parse_memory_info(&info),
        Err(e) => {
            warn!(error = %e, "page cache: could not read Redis's memory");
            None
        }
    }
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

    /// Unset, the page cache is on (B644); `0` turns it off.
    #[test]
    fn the_setting_defaults_to_on_and_zero_is_off() {
        let config = PageCacheConfig::from_lookup(&lookup(&[])).unwrap();
        assert_eq!(config.ttl_secs, DEFAULT_TTL_SECS);
        assert_eq!(config.ttl_secs, 300);
        assert!(config.enabled());
        let off = PageCacheConfig::from_lookup(&lookup(&[("PAGE_CACHE_TTL", "0")])).unwrap();
        assert!(!off.enabled());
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
            fields: entry_fields(Uuid::nil(), &["site".into(), "item:1".into()]),
            versions: vec![0, 3, 1, 0],
            epoch: "e".into(),
            map: true,
        };
        let json = serde_json::to_string(&entry).unwrap();
        assert_eq!(serde_json::from_str::<Entry>(&json).unwrap(), entry);
    }

    /// An entry with no `map` reads as a page without one.
    #[test]
    fn an_entry_from_before_maps_reads_as_no_map() {
        let json = r#"{"status":200,"content_type":"text/html","content_language":null,"body":"<p>x</p>","tags":["site"],"fields":["site"],"versions":[0],"epoch":"e"}"#;
        let entry: Entry = serde_json::from_str(json).unwrap();
        assert!(!entry.map);
    }

    /// A page of a site is checked against each tag in the site's form and
    /// as it is, and against nothing of another site.
    #[test]
    fn the_fields_name_each_tag_in_both_forms_of_the_site_alone() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let tags = vec!["site".to_string(), "item:1".to_string()];
        let fields = entry_fields(a, &tags);
        assert_eq!(fields.len(), 4);
        for tag in &tags {
            assert!(fields.contains(tag));
            assert!(fields.contains(&crate::edge_cache::tags::site_form(a, tag)));
            assert!(!fields.contains(&crate::edge_cache::tags::site_form(b, tag)));
        }
        assert_ne!(site_purges_key(a), site_purges_key(b));
        assert_ne!(site_purges_key(a), NETWORK_PURGES_KEY);
        assert!(TAGS_KEY.starts_with(KEY_PREFIX) && KEY_PREFIX == "page:v2:");
    }

    #[test]
    fn the_memory_ceiling_is_three_quarters_or_512_mib_and_unknown_stores_nothing() {
        let mib = 1024 * 1024;
        let at = |used, maxmemory| below_ceiling(Some(MemoryReading { used, maxmemory }));
        assert!(at(74 * mib, 100 * mib));
        assert!(!at(75 * mib, 100 * mib));
        assert!(!at(100 * mib, 100 * mib));
        assert!(at(512 * mib - 1, 0));
        assert!(!at(512 * mib, 0));
        assert!(!below_ceiling(None));
        assert!(at(u64::MAX - 1, u64::MAX));
    }

    #[test]
    fn the_memory_figures_are_read_from_info() {
        let info = "# Memory\r\nused_memory:1048576\r\nused_memory_human:1.00M\r\n\
                    maxmemory:4194304\r\nmaxmemory_policy:noeviction\r\n";
        assert_eq!(
            parse_memory_info(info),
            Some(MemoryReading {
                used: 1_048_576,
                maxmemory: 4_194_304
            })
        );
        assert_eq!(parse_memory_info("# Memory\r\nused_memory:12\r\n"), None);
        assert_eq!(parse_memory_info("garbage"), None);
    }
}
