//! A share of an in-process cache per site (BG66a).
//!
//! The redirect cache and the exact alias cache are keyed by the request's
//! site and the path, and capped at one entry count for the whole install.
//! Without a share, one site requesting many distinct paths filled the cap:
//! the redirect cache then cached nothing for any other site, and the alias
//! cache evicted other sites' entries. With one, each site holds at most a
//! fifth of the cap ([`SITE_SHARE_DIVISOR`]); a site at its share caches
//! nothing more until its own entries expire, so its flood costs its own
//! cache misses and no other site's. It takes five sites flooding at once to
//! fill the cap.
//!
//! Only a site's own host has a share: the key's site is `Some` and is not
//! the network's own ([`DEFAULT_TENANT_ID`]). A single site (no scope, key
//! `None`) and the network host keep the whole cap, exactly as before, and
//! pay nothing for the counting.
//!
//! The trade off against a cache per site under a global cap: one cache keeps
//! the memory bound at the cap whatever the number of sites, and a share
//! keeps a busy site's first entries rather than evicting them, at the price
//! of a site whose working set outgrows its share caching only part of it
//! (the rest costs the indexed lookup a miss costs). See
//! `docs/design/hosted-tenancy.md`, "Noisy neighbours".

use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use moka::notification::RemovalCause;
use uuid::Uuid;

use crate::models::tenant::DEFAULT_TENANT_ID;

/// A site's share of a cache is its capacity divided by this: a fifth.
pub const SITE_SHARE_DIVISOR: u64 = 5;

/// The site whose share an entry keyed by `tenant` counts in: `None` for a
/// key with no site (a single site) and for the network's own, which keep
/// the whole cap.
pub fn site_of(tenant: Option<Uuid>) -> Option<Uuid> {
    tenant.filter(|t| *t != DEFAULT_TENANT_ID)
}

/// How many entries each site holds in one cache, and the share none may
/// pass. Counted only for sites ([`site_of`]); everything else is admitted
/// without a count.
#[derive(Debug)]
pub struct SiteShares {
    share: usize,
    held: DashMap<Uuid, usize>,
}

impl SiteShares {
    /// Shares of a cache of `capacity` entries: [`SITE_SHARE_DIVISOR`] each.
    pub fn new(capacity: u64) -> Self {
        Self {
            share: usize::try_from(capacity / SITE_SHARE_DIVISOR)
                .unwrap_or(usize::MAX)
                .max(1),
            held: DashMap::new(),
        }
    }

    /// The most entries one site may hold.
    pub fn share(&self) -> usize {
        self.share
    }

    /// Take a place for one more entry of `tenant`'s: `false` when it is a
    /// site already holding its share, which then caches nothing more.
    pub fn try_take(&self, tenant: Option<Uuid>) -> bool {
        let Some(site) = site_of(tenant) else {
            return true;
        };
        let mut held = self.held.entry(site).or_insert(0);
        if *held >= self.share {
            return false;
        }
        *held += 1;
        true
    }

    /// Give back a place [`Self::try_take`] took: the entry was not stored,
    /// or it has left the cache.
    pub fn release(&self, tenant: Option<Uuid>) {
        let Some(site) = site_of(tenant) else {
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
        site_of(tenant)
            .and_then(|site| self.held.get(&site).map(|held| *held))
            .unwrap_or(0)
    }

    /// Forget every count, when the cache itself is emptied at once.
    pub fn clear(&self) {
        self.held.clear();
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
    /// A cache of at most `capacity` entries, each kept at most `ttl`.
    pub fn new(capacity: u64, ttl: Duration) -> Self {
        let shares = Arc::new(SiteShares::new(capacity));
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

    /// The entry of `site` (`None`: no site's) at `key`.
    pub fn get(&self, site: Option<Uuid>, key: &K) -> Option<V> {
        self.cache.get(&(site, key.clone()))
    }

    /// Store `value` at `key` for `site`, unless the site holds its share
    /// already or a live entry is there (which is kept).
    pub fn insert(&self, site: Option<Uuid>, key: K, value: V) {
        if !self.shares.try_take(site) {
            return;
        }
        let entry = self.cache.entry((site, key)).or_insert(value);
        if !entry.is_fresh() {
            self.shares.release(site);
        }
    }

    /// Drop `site`'s entry at `key`, if any.
    pub fn invalidate(&self, site: Option<Uuid>, key: &K) {
        self.cache.invalidate(&(site, key.clone()));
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

    #[test]
    fn a_site_stops_at_its_share_and_others_do_not() {
        let shares = SiteShares::new(100);
        assert_eq!(shares.share(), 20);
        let (a, b) = (Some(Uuid::now_v7()), Some(Uuid::now_v7()));
        for _ in 0..20 {
            assert!(shares.try_take(a));
        }
        assert!(!shares.try_take(a), "the 21st place is refused");
        assert!(shares.try_take(b), "another site still has its share");
        shares.release(a);
        assert!(shares.try_take(a), "a released place can be taken again");
    }

    #[test]
    fn no_site_and_the_network_are_never_counted() {
        let shares = SiteShares::new(10);
        for _ in 0..100 {
            assert!(shares.try_take(None));
            assert!(shares.try_take(Some(DEFAULT_TENANT_ID)));
        }
        assert_eq!(shares.held(None), 0);
        assert_eq!(shares.held(Some(DEFAULT_TENANT_ID)), 0);
    }

    #[test]
    fn an_entry_leaving_the_cache_gives_its_place_back() {
        let cache: SiteShareCache<u32, u32> = SiteShareCache::new(50, Duration::from_secs(60));
        let a = Some(Uuid::now_v7());
        for n in 0..10 {
            cache.insert(a, n, n);
        }
        cache.run_pending_tasks();
        assert_eq!(cache.held(a), 10, "the share is 10");
        cache.insert(a, 99, 99);
        assert_eq!(
            cache.get(a, &99),
            None,
            "a site at its share caches nothing more"
        );
        // Storing a key already there keeps the entry and the count.
        cache.insert(a, 3, 300);
        assert_eq!(cache.get(a, &3), Some(3));
        assert_eq!(cache.held(a), 10);
        cache.invalidate_all();
        cache.run_pending_tasks();
        assert_eq!(
            cache.held(a),
            0,
            "every place comes back when the cache is emptied"
        );
        cache.insert(a, 99, 99);
        assert_eq!(cache.get(a, &99), Some(99));
    }
}
