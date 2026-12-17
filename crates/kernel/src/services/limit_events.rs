//! Limit events, counted per site (BG66c).
//!
//! On a `host` mode install a site meets a limit in five ways: its request
//! budget refuses a request, its write budget refuses a write, the per IP
//! bucket refuses a request on its host, or the redirect or the alias cache
//! skips an insert because the site holds its share. Each is an event of
//! that [`LimitKind`] for that site. The network administrator's report
//! ([`crate::services::limit_report`]) reads them to show which sites keep
//! meeting their limits.
//!
//! A flood is exactly when these happen most, so counting must not add load:
//!
//! - **On the request path, one atomic add.** [`LimitEvents::record`] adds 1
//!   to the site's in-process count for the kind (a `DashMap` slot, made on
//!   the site's first event) and to the install wide Prometheus counter. No
//!   SQL, no Redis, no log line.
//! - **A warning, rate limited.** The first event of a kind for a site in a
//!   15 minute window ([`WARN_WINDOW_SECS`]) writes one `warn` line naming
//!   the site, the kind and its limit; the rest of the window only counts.
//!   A flood of 10,000 refusals writes one line per site and kind.
//! - **Flushed in batches.** Every [`FLUSH_PERIOD`] each server moves its
//!   counts into Redis in one pipeline: `HINCRBY limit_events:<hour>
//!   <site>:<kind> <n>` per count, the hour being Unix seconds over 3,600,
//!   and an `EXPIRE` of [`BUCKET_TTL_SECS`] (nine days) on each hour's hash.
//!   Every server adds into the same hash, so the counts add up across
//!   servers and survive a restart; a failed flush puts the counts back for
//!   the next one.
//! - **Bounded memory.** A flush forgets a site's slot once it is empty and
//!   its warning window has passed, so a site with no events holds nothing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::Context;
use dashmap::DashMap;
use uuid::Uuid;

use crate::redis_conn::BoundedRedis;

/// How a site met a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LimitKind {
    /// The site's request budget refused a request.
    Requests,
    /// The site's write budget refused a write.
    Writes,
    /// The per IP bucket refused a request on the site's host.
    Ip,
    /// The redirect cache skipped an insert: the site held its share.
    RedirectCache,
    /// The exact alias cache skipped an insert: the site held its share.
    AliasCache,
}

impl LimitKind {
    /// Every kind, in the order the report shows them.
    pub const ALL: [LimitKind; 5] = [
        LimitKind::Requests,
        LimitKind::Writes,
        LimitKind::Ip,
        LimitKind::RedirectCache,
        LimitKind::AliasCache,
    ];

    /// The kind's name in Redis fields, log lines and the report.
    pub fn as_str(self) -> &'static str {
        match self {
            LimitKind::Requests => "requests",
            LimitKind::Writes => "writes",
            LimitKind::Ip => "ip",
            LimitKind::RedirectCache => "redirect_cache",
            LimitKind::AliasCache => "alias_cache",
        }
    }

    /// The kind named `name` ([`Self::as_str`]).
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    /// The kind's Prometheus labels: `kind` (`requests`, `writes`, `ip` or
    /// `cache`) and `cache` (`redirect` or `alias` for a cache, else empty).
    pub fn metric_labels(self) -> (&'static str, &'static str) {
        match self {
            LimitKind::Requests => ("requests", ""),
            LimitKind::Writes => ("writes", ""),
            LimitKind::Ip => ("ip", ""),
            LimitKind::RedirectCache => ("cache", "redirect"),
            LimitKind::AliasCache => ("cache", "alias"),
        }
    }
}

impl std::fmt::Display for LimitKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A warning window: the first event of a kind for a site in one writes the
/// warning, the rest only count. Fifteen minutes.
pub const WARN_WINDOW_SECS: i64 = 15 * 60;

/// How long an hourly bucket lives in Redis: nine days, so the report's
/// seven are whole whenever it is read.
pub const BUCKET_TTL_SECS: i64 = 9 * 24 * 3600;

/// How often each server flushes its counts to Redis.
pub const FLUSH_PERIOD: Duration = Duration::from_secs(60);

/// The prefix of every hourly bucket's key.
pub const BUCKET_PREFIX: &str = "limit_events:";

/// The Redis hash holding every site's counts for `hour` (Unix seconds over
/// 3,600).
pub fn bucket_key(hour: i64) -> String {
    format!("{BUCKET_PREFIX}{hour}")
}

/// The field of an hourly bucket holding `site`'s count of `kind`.
pub fn bucket_field(site: Uuid, kind: LimitKind) -> String {
    format!("{site}:{kind}")
}

/// The site and kind a bucket field names, `None` for a field this version
/// does not know.
fn parse_field(field: &str) -> Option<(Uuid, LimitKind)> {
    let (site, kind) = field.split_once(':')?;
    Some((Uuid::parse_str(site).ok()?, LimitKind::parse(kind)?))
}

/// One site's count of one kind, and the window its last warning was in.
#[derive(Debug)]
struct Slot {
    count: AtomicU64,
    /// [`WARN_WINDOW_SECS`] windows since the epoch; `i64::MIN` before the
    /// first warning.
    warned: AtomicI64,
}

impl Slot {
    fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            warned: AtomicI64::new(i64::MIN),
        }
    }

    /// Count one event in `window`: whether it is the window's first warning.
    fn count(&self, window: i64) -> bool {
        self.count.fetch_add(1, Ordering::Relaxed);
        let last = self.warned.load(Ordering::Relaxed);
        last < window
            && self
                .warned
                .compare_exchange(last, window, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
    }
}

/// One server's counts of limit events not flushed yet, by site and kind.
#[derive(Debug, Default)]
pub struct LimitEvents {
    slots: DashMap<(Uuid, LimitKind), Slot>,
    /// Each site's machine name, for the warning; published by the tenant
    /// directory.
    names: parking_lot::RwLock<Arc<HashMap<Uuid, Arc<str>>>>,
    warnings: AtomicU64,
    /// Held across a flush's drain and write, and by [`Self::discard`], so a
    /// discard never lands between the two.
    flushing: tokio::sync::Mutex<()>,
}

impl LimitEvents {
    /// No counts.
    pub fn new() -> Self {
        Self::default()
    }

    /// Count one event of `kind` for `site`, whose limit (a budget a minute,
    /// or a share in entries) is `limit`: one atomic add here and one in the
    /// install wide metric. The first of a window also writes the warning;
    /// whether this did is returned.
    pub fn record(&self, site: Uuid, kind: LimitKind, limit: u64) -> bool {
        self.record_at(site, kind, limit, chrono::Utc::now().timestamp())
    }

    /// [`Self::record`] at `now` (Unix seconds).
    pub fn record_at(&self, site: Uuid, kind: LimitKind, limit: u64, now: i64) -> bool {
        crate::metrics::record_limit_event(kind);
        let window = now.div_euclid(WARN_WINDOW_SECS);
        let first = match self.slots.get(&(site, kind)) {
            Some(slot) => slot.count(window),
            None => self
                .slots
                .entry((site, kind))
                .or_insert_with(Slot::new)
                .count(window),
        };
        if first {
            self.warnings.fetch_add(1, Ordering::Relaxed);
            let name = self.names.read().get(&site).cloned();
            tracing::warn!(
                site = %site,
                machine_name = name.as_deref().unwrap_or("-"),
                kind = %kind,
                limit,
                "a site met its limit; further events of this kind in the next 15 minutes are counted, not logged"
            );
        }
        first
    }

    /// Replace the machine names the warning names sites by.
    pub fn set_names(&self, names: HashMap<Uuid, Arc<str>>) {
        let old = std::mem::replace(&mut *self.names.write(), Arc::new(names));
        drop(old);
    }

    /// `site`'s count of `kind` not flushed yet.
    pub fn pending(&self, site: Uuid, kind: LimitKind) -> u64 {
        self.slots
            .get(&(site, kind))
            .map_or(0, |slot| slot.count.load(Ordering::Relaxed))
    }

    /// How many site and kind slots this server holds.
    pub fn tracked(&self) -> usize {
        self.slots.len()
    }

    /// How many warnings this server has written.
    pub fn warnings_written(&self) -> u64 {
        self.warnings.load(Ordering::Relaxed)
    }

    /// Take every count, leaving each slot at zero, and forget the slots
    /// with nothing counted whose warning window is over at `now`.
    fn drain(&self, now: i64) -> Vec<(Uuid, LimitKind, u64)> {
        let mut drained = Vec::new();
        for slot in self.slots.iter() {
            let n = slot.count.swap(0, Ordering::Relaxed);
            if n > 0 {
                drained.push((slot.key().0, slot.key().1, n));
            }
        }
        let window = now.div_euclid(WARN_WINDOW_SECS);
        self.slots.retain(|_, slot| {
            slot.count.load(Ordering::Relaxed) > 0 || slot.warned.load(Ordering::Relaxed) >= window
        });
        drained
    }

    /// Put back counts a flush could not write.
    fn restore(&self, drained: &[(Uuid, LimitKind, u64)]) {
        for (site, kind, n) in drained {
            self.slots
                .entry((*site, *kind))
                .or_insert_with(Slot::new)
                .count
                .fetch_add(*n, Ordering::Relaxed);
        }
    }

    /// Move every count into the current hour's bucket in Redis: one
    /// pipeline. The number of counts written.
    ///
    /// # Errors
    ///
    /// When Redis cannot be reached or refuses the pipeline; the counts are
    /// kept for the next flush.
    pub async fn flush(&self, redis: &redis::Client) -> anyhow::Result<usize> {
        self.flush_at(redis, chrono::Utc::now().timestamp()).await
    }

    /// [`Self::flush`] into the bucket of `now` (Unix seconds).
    ///
    /// # Errors
    ///
    /// As [`Self::flush`].
    pub async fn flush_at(&self, redis: &redis::Client, now: i64) -> anyhow::Result<usize> {
        let _turn = self.flushing.lock().await;
        let drained = self.drain(now);
        if drained.is_empty() {
            return Ok(0);
        }
        let key = bucket_key(now.div_euclid(3600));
        let mut pipe = redis::pipe();
        for (site, kind, n) in &drained {
            pipe.hincr(&key, bucket_field(*site, *kind), *n).ignore();
        }
        pipe.expire(&key, BUCKET_TTL_SECS).ignore();
        let written = async {
            let mut conn = redis.bounded_connection().await?;
            pipe.query_async::<()>(&mut conn).await
        }
        .await;
        match written {
            Ok(()) => Ok(drained.len()),
            Err(e) => {
                self.restore(&drained);
                Err(e).context("failed to flush the limit event counts")
            }
        }
    }

    /// Drop every count of `site` not flushed yet, after any flush in
    /// progress has written: for a site being removed.
    pub async fn discard(&self, site: Uuid) {
        let _turn = self.flushing.lock().await;
        self.slots.retain(|(slot_site, _), _| *slot_site != site);
    }
}

static INSTALLED: LazyLock<LimitEvents> = LazyLock::new(LimitEvents::new);

/// This process's counts: the ones the request path and the serving caches
/// record into, and [`spawn_flush`] flushes.
pub fn installed() -> &'static LimitEvents {
    &INSTALLED
}

/// Flush [`installed`] into `redis` every [`FLUSH_PERIOD`], off the request
/// path, while `alive` says the server runs. A failed flush is warned of
/// once until one succeeds again.
pub fn spawn_flush(redis: redis::Client, alive: impl Fn() -> bool + Send + 'static) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(FLUSH_PERIOD);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        let mut failing = false;
        loop {
            tick.tick().await;
            if !alive() {
                break;
            }
            match installed().flush(&redis).await {
                Ok(_) if failing => {
                    tracing::info!("limit event counts flushed again");
                    failing = false;
                }
                Ok(_) => {}
                Err(e) if !failing => {
                    tracing::warn!(error = %e, "failed to flush the limit event counts; kept for the next try");
                    failing = true;
                }
                Err(_) => {}
            }
        }
    });
}

/// Every site's counts in each of the last `hours` hourly buckets up to the
/// one holding `now`: index 0 is the hour in progress, 1 the one before, and
/// so on. One pipeline.
///
/// # Errors
///
/// When Redis cannot be reached or a bucket cannot be read.
pub async fn hourly(
    redis: &redis::Client,
    now: i64,
    hours: u32,
) -> anyhow::Result<Vec<HashMap<(Uuid, LimitKind), u64>>> {
    let hour = now.div_euclid(3600);
    let mut pipe = redis::pipe();
    for back in 0..i64::from(hours) {
        pipe.hgetall(bucket_key(hour - back));
    }
    let mut conn = redis
        .bounded_connection()
        .await
        .context("failed to reach Redis for the limit events")?;
    let buckets: Vec<HashMap<String, u64>> = pipe
        .query_async(&mut conn)
        .await
        .context("failed to read the limit event buckets")?;
    Ok(buckets
        .into_iter()
        .map(|bucket| {
            bucket
                .into_iter()
                .filter_map(|(field, n)| parse_field(&field).map(|key| (key, n)))
                .collect()
        })
        .collect())
}

/// `site`'s counts over the last `hours` hourly buckets up to `now`, summed
/// by kind.
///
/// # Errors
///
/// As [`hourly`].
pub async fn site_counts(
    redis: &redis::Client,
    site: Uuid,
    now: i64,
    hours: u32,
) -> anyhow::Result<HashMap<LimitKind, u64>> {
    let mut counts = HashMap::new();
    for bucket in hourly(redis, now, hours).await? {
        for ((of, kind), n) in bucket {
            if of == site {
                *counts.entry(kind).or_insert(0) += n;
            }
        }
    }
    Ok(counts)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_field_names_its_site_and_kind() {
        let site = Uuid::now_v7();
        for kind in LimitKind::ALL {
            assert_eq!(parse_field(&bucket_field(site, kind)), Some((site, kind)));
        }
        assert_eq!(parse_field("nonsense"), None);
        assert_eq!(parse_field(&format!("{site}:later_kind")), None);
    }

    #[test]
    fn one_warning_per_site_and_kind_per_window() {
        let events = LimitEvents::new();
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let start = 100 * WARN_WINDOW_SECS;
        assert!(events.record_at(a, LimitKind::Requests, 5, start));
        assert!(!events.record_at(a, LimitKind::Requests, 5, start + 10));
        assert!(events.record_at(a, LimitKind::Writes, 5, start + 10));
        assert!(events.record_at(b, LimitKind::Requests, 5, start + 10));
        assert!(!events.record_at(a, LimitKind::Requests, 5, start + WARN_WINDOW_SECS - 1));
        assert!(events.record_at(a, LimitKind::Requests, 5, start + WARN_WINDOW_SECS));
        assert_eq!(events.warnings_written(), 4);
        assert_eq!(events.pending(a, LimitKind::Requests), 4);
    }

    #[test]
    fn a_drain_takes_the_counts_and_forgets_quiet_sites_after_their_window() {
        let events = LimitEvents::new();
        let site = Uuid::now_v7();
        let start = 7 * WARN_WINDOW_SECS;
        events.record_at(site, LimitKind::Ip, 20, start);
        events.record_at(site, LimitKind::Ip, 20, start);
        assert_eq!(events.drain(start), vec![(site, LimitKind::Ip, 2)]);
        assert_eq!(events.tracked(), 1, "kept while its warning window runs");
        assert!(
            !events.record_at(site, LimitKind::Ip, 20, start + 1),
            "so the window's warning is not written twice"
        );
        assert_eq!(events.drain(start + 1).len(), 1);
        assert!(events.drain(start + WARN_WINDOW_SECS).is_empty());
        assert_eq!(events.tracked(), 0, "a quiet site holds nothing");
    }

    #[test]
    fn a_failed_flush_keeps_the_counts() {
        let events = LimitEvents::new();
        let site = Uuid::now_v7();
        events.record_at(site, LimitKind::Writes, 3, 0);
        let drained = events.drain(0);
        events.restore(&drained);
        assert_eq!(events.pending(site, LimitKind::Writes), 1);
    }

    #[test]
    fn every_kind_has_its_own_name_and_labels() {
        let names: std::collections::HashSet<_> =
            LimitKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(names.len(), LimitKind::ALL.len());
        let labels: std::collections::HashSet<_> =
            LimitKind::ALL.iter().map(|k| k.metric_labels()).collect();
        assert_eq!(labels.len(), LimitKind::ALL.len());
        for kind in LimitKind::ALL {
            assert_eq!(LimitKind::parse(kind.as_str()), Some(kind));
        }
    }
}
