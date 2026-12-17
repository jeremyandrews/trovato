//! A share of an in-process cache per site (BG66a, BG66c).
//!
//! The redirect cache and the exact alias cache are keyed by the request's
//! site and the path, and capped at one entry count for the whole install.
//! Without a share, one site requesting many distinct paths filled the cap:
//! the redirect cache then cached nothing for any other site, and the alias
//! cache evicted other sites' entries. With one, each site holds at most its
//! share of the cap, a fifth by default ([`DEFAULT_SHARE_PERCENT`]); a site at
//! its share caches nothing more until its own entries expire, so its flood
//! costs its own cache misses and no other site's.
//!
//! Every key with a site has a share: each site's own host and, since BG66c,
//! the network host, whose key is the network's own tenant
//! ([`DEFAULT_TENANT_ID`](crate::models::tenant::DEFAULT_TENANT_ID)). Only a
//! single site (no scope, key `None`) keeps the whole cap, exactly as before,
//! and pays nothing for the counting.
//!
//! The share is a percentage of the cap ([`SharePolicy`]): an install wide
//! default ([`SHARE_ENV`], else the [`SHARE_CONFIG_KEY`] setting, else
//! [`DEFAULT_SHARE_PERCENT`]) and each site's own, the network's included,
//! set with `trovato site limits`. The tenant directory publishes the policy
//! to [`installed`] on every reload, so a change is live without a restart
//! within the same delay as a changed request budget. A lowered share evicts
//! nothing: a site over it caches nothing new until enough of its entries
//! leave.
//!
//! A cache built with [`SiteShareCache::installed`] (or
//! `RedirectCache::installed`) counts every insert it skips at a share in
//! [`crate::services::limit_events`], one atomic add, for the network
//! administrator's report.
//!
//! The trade off against a cache per site under a global cap: one cache keeps
//! the memory bound at the cap whatever the number of sites, and a share
//! keeps a busy site's first entries rather than evicting them, at the price
//! of a site whose working set outgrows its share caching only part of it
//! (the rest costs the indexed lookup a miss costs). See
//! `docs/design/hosted-tenancy.md`, "Noisy neighbours".

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use dashmap::DashMap;
use moka::notification::RemovalCause;
use uuid::Uuid;

use crate::services::limit_events::{self, LimitEvents, LimitKind};

/// A site's share of a cache by default: a fifth of its capacity.
pub const DEFAULT_SHARE_PERCENT: u8 = 20;

/// The `site_config` key (the network's own row) holding the install wide
/// share, a percentage from 1 to 100. Read on every tenant directory reload.
pub const SHARE_CONFIG_KEY: &str = "rate_limit.site_cache_share";

/// The environment variable holding the install wide share; it wins over
/// [`SHARE_CONFIG_KEY`], as every rate limit variable wins over its setting.
pub const SHARE_ENV: &str = "TROVATO_RATE_LIMIT_SITE_CACHE_SHARE";

/// `raw` as a share percentage: a whole number from 1 to 100, surrounding
/// whitespace allowed. `None` for anything else.
pub fn parse_percent(raw: &str) -> Option<u8> {
    raw.trim()
        .parse::<u8>()
        .ok()
        .filter(|percent| (1..=100).contains(percent))
}

/// The install wide share in effect: `env` (the [`SHARE_ENV`] variable, as
/// parsed at startup), else the `stored` [`SHARE_CONFIG_KEY`] setting (a
/// number or a string holding one), else [`DEFAULT_SHARE_PERCENT`]. A stored
/// value that is not a percentage from 1 to 100 is warned of and the default
/// used. The one reading of it, for the servers and the CLI alike.
pub fn effective_default_percent(env: Option<u8>, stored: Option<&serde_json::Value>) -> u8 {
    if let Some(share) = env {
        return share;
    }
    let Some(value) = stored else {
        return DEFAULT_SHARE_PERCENT;
    };
    let raw = match value {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    parse_percent(&raw).unwrap_or_else(|| {
        tracing::warn!(
            key = SHARE_CONFIG_KEY,
            value = %raw,
            "the install wide cache share is not a percentage from 1 to 100; keeping the default"
        );
        DEFAULT_SHARE_PERCENT
    })
}

/// The entries `percent` of a cache of `capacity` entries comes to: at
/// least 1 and at most the whole cap.
pub fn share_of(capacity: u64, percent: u8) -> u64 {
    let percent = u64::from(percent.clamp(1, 100));
    (capacity.saturating_mul(percent) / 100).clamp(1, capacity.max(1))
}

/// Each site's share of a cache, as a percentage of its capacity: the
/// install wide default and the sites (the network included) with their
/// own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharePolicy {
    default_percent: u8,
    own: HashMap<Uuid, u8>,
}

impl Default for SharePolicy {
    fn default() -> Self {
        Self {
            default_percent: DEFAULT_SHARE_PERCENT,
            own: HashMap::new(),
        }
    }
}

impl SharePolicy {
    /// A policy of `default_percent` for every site but those in `own`. A
    /// percentage outside 1 to 100 is brought inside it.
    pub fn new(default_percent: u8, own: HashMap<Uuid, u8>) -> Self {
        Self {
            default_percent: default_percent.clamp(1, 100),
            own: own
                .into_iter()
                .map(|(site, percent)| (site, percent.clamp(1, 100)))
                .collect(),
        }
    }

    /// The install wide share.
    pub fn default_percent(&self) -> u8 {
        self.default_percent
    }

    /// `site`'s own share, where the operator set one.
    pub fn own_percent(&self, site: Uuid) -> Option<u8> {
        self.own.get(&site).copied()
    }

    /// The share `site` has: its own, else the install wide one.
    pub fn percent_of(&self, site: Uuid) -> u8 {
        self.own_percent(site).unwrap_or(self.default_percent)
    }
}

/// The share policy a set of caches reads, replaced whole by
/// [`Self::publish`]. A read is a `parking_lot` read lock around a hash
/// lookup, taken only when a cache stores an entry, never on a hit.
#[derive(Debug, Default)]
pub struct ShareSettings {
    policy: parking_lot::RwLock<Arc<SharePolicy>>,
}

impl ShareSettings {
    /// Settings holding `policy`.
    pub fn new(policy: SharePolicy) -> Self {
        Self {
            policy: parking_lot::RwLock::new(Arc::new(policy)),
        }
    }

    /// Replace the policy: every cache reading these settings stores by it
    /// from its next insert. Nothing already cached is evicted.
    pub fn publish(&self, policy: SharePolicy) {
        let old = std::mem::replace(&mut *self.policy.write(), Arc::new(policy));
        drop(old);
    }

    /// The policy now.
    pub fn policy(&self) -> Arc<SharePolicy> {
        Arc::clone(&self.policy.read())
    }

    /// The percentage `site` has now.
    pub fn percent_of(&self, site: Uuid) -> u8 {
        self.policy.read().percent_of(site)
    }
}

static INSTALLED: LazyLock<Arc<ShareSettings>> =
    LazyLock::new(|| Arc::new(ShareSettings::default()));

/// This process's share settings, the ones the serving caches read: the
/// tenant directory publishes the stored policy here on every reload
/// ([`crate::middleware::TenantDirectory::reload_from_db`]).
pub fn installed() -> &'static Arc<ShareSettings> {
    &INSTALLED
}

/// How many entries each site holds in one cache, and the share none may
/// pass. Counted only for a key with a site; a key with none is admitted
/// without a count.
#[derive(Debug)]
pub struct SiteShares {
    capacity: u64,
    settings: Arc<ShareSettings>,
    /// Where a skipped insert is counted, and as what; `None` counts nothing.
    events: Option<(&'static LimitEvents, LimitKind)>,
    held: DashMap<Uuid, usize>,
}

impl SiteShares {
    /// Shares of a cache of `capacity` entries under settings of its own at
    /// the default share, counting no event: for a cache outside the
    /// serving path (a test, a measurement).
    pub fn new(capacity: u64) -> Self {
        Self::with_settings(capacity, Arc::new(ShareSettings::default()))
    }

    /// Shares of a cache of `capacity` entries under `settings`, counting
    /// no event.
    pub fn with_settings(capacity: u64, settings: Arc<ShareSettings>) -> Self {
        Self {
            capacity,
            settings,
            events: None,
            held: DashMap::new(),
        }
    }

    /// The shares of a serving cache of `capacity` entries: the
    /// [`installed`] settings, and every skipped insert counted in
    /// [`limit_events::installed`] as `kind`.
    pub fn installed(capacity: u64, kind: LimitKind) -> Self {
        let mut shares = Self::with_settings(capacity, Arc::clone(installed()));
        shares.events = Some((limit_events::installed(), kind));
        shares
    }

    /// The most entries `tenant` may hold: the whole capacity for a key with
    /// no site.
    pub fn share_for(&self, tenant: Option<Uuid>) -> u64 {
        match tenant {
            Some(site) => share_of(self.capacity, self.settings.percent_of(site)),
            None => self.capacity,
        }
    }

    /// Take a place for one more entry of `tenant`'s: `false` when it is a
    /// site already holding its share (or more, after its share was
    /// lowered), which then caches nothing more.
    pub fn try_take(&self, tenant: Option<Uuid>) -> bool {
        self.take(tenant).is_ok()
    }

    /// [`Self::try_take`], refusing with the share the site holds, which a
    /// skipped insert is counted against ([`Self::count_skip`]) without
    /// reading the settings again.
    ///
    /// # Errors
    ///
    /// The site's share, when it holds that many entries or more.
    pub fn take(&self, tenant: Option<Uuid>) -> Result<(), u64> {
        let Some(site) = tenant else {
            return Ok(());
        };
        let share = self.share_for(tenant);
        let mut held = self.held.entry(site).or_insert(0);
        if *held as u64 >= share {
            return Err(share);
        }
        *held += 1;
        Ok(())
    }

    /// Whether `tenant` holds more than its share: its share was lowered
    /// below what it held. `None` when it does not, else its share.
    pub fn over_share(&self, tenant: Option<Uuid>) -> Option<u64> {
        let share = self.share_for(tenant);
        (self.held(tenant) as u64 > share && tenant.is_some()).then_some(share)
    }

    /// Count one insert of `tenant`'s skipped because it holds its `share`,
    /// where these shares count events: one atomic add.
    pub fn count_skip(&self, tenant: Option<Uuid>, share: u64) {
        if let (Some(site), Some((events, kind))) = (tenant, self.events) {
            events.record(site, kind, share);
        }
    }

    /// Give back a place [`Self::try_take`] took: the entry was not stored,
    /// or it has left the cache.
    pub fn release(&self, tenant: Option<Uuid>) {
        let Some(site) = tenant else {
            return;
        };
        if let Some(mut held) = self.held.get_mut(&site) {
            *held = held.saturating_sub(1);
            let empty = *held == 0;
            drop(held);
            if empty {
                self.held.remove_if(&site, |_, held| *held == 0);
            }
        }
    }

    /// How many entries `tenant` holds: 0 for a key with no share.
    pub fn held(&self, tenant: Option<Uuid>) -> usize {
        tenant
            .and_then(|site| self.held.get(&site).map(|held| *held))
            .unwrap_or(0)
    }
}

/// A moka cache keyed by site and `K`, capped at one capacity for the whole
/// install, in which each site holds at most its share (see the module
/// docs).
pub struct SiteShareCache<K, V>
where
    K: Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    cache: moka::sync::Cache<(Option<Uuid>, K), V>,
    shares: Arc<SiteShares>,
}

impl<K, V> SiteShareCache<K, V>
where
    K: Hash + Eq + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    /// A cache of at most `capacity` entries, each kept at most `ttl`, under
    /// share settings of its own at the default share, counting no event:
    /// for a cache outside the serving path.
    pub fn new(capacity: u64, ttl: Duration) -> Self {
        Self::with_shares(capacity, ttl, SiteShares::new(capacity))
    }

    /// A cache of at most `capacity` entries, each kept at most `ttl`, whose
    /// shares follow `settings`.
    pub fn with_settings(capacity: u64, ttl: Duration, settings: Arc<ShareSettings>) -> Self {
        Self::with_shares(capacity, ttl, SiteShares::with_settings(capacity, settings))
    }

    /// A serving cache: the [`installed`] settings, each skipped insert
    /// counted as `kind`.
    pub fn installed(capacity: u64, ttl: Duration, kind: LimitKind) -> Self {
        Self::with_shares(capacity, ttl, SiteShares::installed(capacity, kind))
    }

    fn with_shares(capacity: u64, ttl: Duration, shares: SiteShares) -> Self {
        let shares = Arc::new(shares);
        let released = Arc::clone(&shares);
        let cache = moka::sync::Cache::builder()
            .max_capacity(capacity)
            .time_to_live(ttl)
            // Every way out of the cache gives the site its place back but a
            // replacement, which keeps the place it had: this cache only
            // stores through `entry().or_insert`, so a replacement is only ever
            // of an expired entry, which is reported as expired.
            .eviction_listener(move |key: Arc<(Option<Uuid>, K)>, _, cause| {
                if cause != RemovalCause::Replaced {
                    released.release(key.0);
                }
            })
            .build();
        Self { cache, shares }
    }

    /// The entry at `key`: its site (`None`: no site's) and the rest. The
    /// caller builds the key once and lends it, so a lookup copies nothing.
    pub fn get(&self, key: &(Option<Uuid>, K)) -> Option<V> {
        self.cache.get(key)
    }

    /// Store `value` at `key` (its site and the rest), unless the site holds
    /// its share already or a live entry is there (which is kept).
    pub fn insert(&self, key: (Option<Uuid>, K), value: V) {
        let site = key.0;
        if let Err(share) = self.shares.take(site) {
            self.shares.count_skip(site, share);
            return;
        }
        let entry = self.cache.entry(key).or_insert(value);
        if !entry.is_fresh() {
            self.shares.release(site);
        }
    }

    /// Drop the entry at `key`, if any.
    pub fn invalidate(&self, key: &(Option<Uuid>, K)) {
        self.cache.invalidate(key);
    }

    /// Drop every entry. Each site's place comes back as moka reports the
    /// entries removed.
    pub fn invalidate_all(&self) {
        self.cache.invalidate_all();
    }

    /// Run moka's pending maintenance now (evictions, expiry and their
    /// notifications), for tests and measurements.
    pub fn run_pending_tasks(&self) {
        self.cache.run_pending_tasks();
    }

    /// How many entries `site` holds (0 for a key with no share).
    pub fn held(&self, site: Option<Uuid>) -> u64 {
        self.shares.held(site) as u64
    }

    /// The most entries `site` may hold now (the whole capacity for `None`).
    pub fn share_for(&self, site: Option<Uuid>) -> u64 {
        self.shares.share_for(site)
    }

    /// How many entries the cache holds, every site's together (moka's
    /// estimate, exact after [`Self::run_pending_tasks`]).
    pub fn entry_count(&self) -> u64 {
        self.cache.entry_count()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::models::tenant::DEFAULT_TENANT_ID;

    #[test]
    fn a_site_stops_at_its_share_and_others_do_not() {
        let shares = SiteShares::new(100);
        let (a, b) = (Some(Uuid::now_v7()), Some(Uuid::now_v7()));
        assert_eq!(shares.share_for(a), 20);
        for _ in 0..20 {
            assert!(shares.try_take(a));
        }
        assert!(!shares.try_take(a), "the 21st place is refused");
        assert!(shares.try_take(b), "another site still has its share");
        shares.release(a);
        assert!(shares.try_take(a), "a released place can be taken again");
    }

    #[test]
    fn no_site_is_never_counted_and_the_network_has_a_share() {
        let shares = SiteShares::new(10);
        for _ in 0..100 {
            assert!(shares.try_take(None));
        }
        assert_eq!(shares.held(None), 0);
        assert_eq!(shares.share_for(None), 10);
        let network = Some(DEFAULT_TENANT_ID);
        assert!(shares.try_take(network));
        assert!(shares.try_take(network));
        assert!(!shares.try_take(network), "the network's share is 2 of 10");
        assert_eq!(shares.held(network), 2);
    }

    #[test]
    fn the_install_wide_share_is_the_environment_then_the_setting_then_a_fifth() {
        let stored = serde_json::json!(30);
        assert_eq!(effective_default_percent(Some(7), Some(&stored)), 7);
        assert_eq!(effective_default_percent(None, Some(&stored)), 30);
        assert_eq!(
            effective_default_percent(None, Some(&serde_json::json!(" 40 "))),
            40
        );
        assert_eq!(
            effective_default_percent(None, Some(&serde_json::json!(0))),
            DEFAULT_SHARE_PERCENT
        );
        assert_eq!(
            effective_default_percent(None, Some(&serde_json::json!("ten"))),
            DEFAULT_SHARE_PERCENT
        );
        assert_eq!(effective_default_percent(None, None), DEFAULT_SHARE_PERCENT);
    }

    #[test]
    fn a_share_is_a_percentage_of_the_cap_between_one_entry_and_all() {
        assert_eq!(share_of(10_000, 20), 2_000);
        assert_eq!(share_of(10_000, 1), 100);
        assert_eq!(share_of(10_000, 100), 10_000);
        assert_eq!(share_of(10, 1), 1, "at least one entry");
        assert_eq!(share_of(10, 0), 1, "a percentage below 1 is 1");
        assert_eq!(share_of(10, 200), 10, "never more than the cap");
        for good in ["1", "100", " 20 "] {
            assert!(parse_percent(good).is_some(), "{good}");
        }
        for bad in ["0", "101", "-3", "ten", "", "2.5"] {
            assert_eq!(parse_percent(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_published_policy_is_read_at_the_next_insert() {
        let settings = Arc::new(ShareSettings::default());
        let shares = SiteShares::with_settings(100, Arc::clone(&settings));
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        assert_eq!(shares.share_for(Some(a)), 20);
        settings.publish(SharePolicy::new(10, [(a, 50)].into_iter().collect()));
        assert_eq!(shares.share_for(Some(a)), 50, "a site's own");
        assert_eq!(shares.share_for(Some(b)), 10, "the install wide one");
        assert_eq!(settings.policy().own_percent(b), None);
    }

    #[test]
    fn an_entry_leaving_the_cache_gives_its_place_back() {
        let cache: SiteShareCache<u32, u32> = SiteShareCache::new(50, Duration::from_secs(60));
        let a = Some(Uuid::now_v7());
        for n in 0..10 {
            cache.insert((a, n), n);
        }
        cache.run_pending_tasks();
        assert_eq!(cache.held(a), 10, "the share is 10");
        cache.insert((a, 99), 99);
        assert_eq!(
            cache.get(&(a, 99)),
            None,
            "a site at its share caches nothing more"
        );
        // Storing a key already there keeps the entry and the count.
        cache.insert((a, 3), 300);
        assert_eq!(cache.get(&(a, 3)), Some(3));
        assert_eq!(cache.held(a), 10);
        cache.invalidate_all();
        cache.run_pending_tasks();
        assert_eq!(
            cache.held(a),
            0,
            "every place comes back when the cache is emptied"
        );
        cache.insert((a, 99), 99);
        assert_eq!(cache.get(&(a, 99)), Some(99));
    }

    #[test]
    fn a_counted_cache_counts_each_skipped_insert_for_its_site() {
        let site = Uuid::now_v7();
        let shares = SiteShares::installed(10, LimitKind::AliasCache);
        let before = limit_events::installed().pending(site, LimitKind::AliasCache);
        for _ in 0..2 {
            assert!(shares.try_take(Some(site)));
        }
        assert!(!shares.try_take(Some(site)));
        shares.count_skip(Some(site), 2);
        shares.count_skip(None, 10);
        assert_eq!(
            limit_events::installed().pending(site, LimitKind::AliasCache),
            before + 1
        );
        // An uncounted one counts nothing.
        let quiet = SiteShares::new(10);
        quiet.count_skip(Some(site), 2);
        assert_eq!(
            limit_events::installed().pending(site, LimitKind::AliasCache),
            before + 1
        );
    }
}
