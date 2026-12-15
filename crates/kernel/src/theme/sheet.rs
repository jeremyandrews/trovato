//! Serving the per site stylesheet (themes part (c), `docs/design/themes.md`,
//! "Compilation (part (c))"): the hash a site's pages link, the memory cache
//! the sheets are served from, and what `/_theme/{sha256}.css` answers.
//!
//! The site comes from the request's host, never from the URL: the hash only
//! says which bytes the page expected. A request for the site's current hash
//! is answered `public, max-age=31536000, immutable` when this binary
//! compiles those very bytes; anything else (another site's hash, an old one,
//! one this binary's compiler no longer produces) gets the site's current
//! sheet with `private, max-age=300`, and nothing is stored under the
//! requested hash.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use bytes::Bytes;
use uuid::Uuid;

use super::compile::SheetPalette;
use super::compile::{compile, sheet_hash};
use super::settings::{FontId, ThemeSettings};

/// `Cache-Control` of the current sheet.
pub const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// `Cache-Control` of every other answer, and of any answer that sets a
/// cookie.
pub const PRIVATE: &str = "private, max-age=300";

/// The most sheets the memory cache holds: about 1.6 MB of sheets at
/// today's 400 bytes each, 16 to 24 MB at the 4 to 6 KB each the design
/// expects once part (d) adds the palettes.
pub const CACHE_CAPACITY: usize = 4096;

/// The sheet a site's pages link: the hash, and the settings revision it was
/// compiled from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetRef {
    /// SHA-256 of the compiled bytes, 64 lowercase hex characters.
    pub sha256: String,
    /// `settings_rev` of the stored `theme_css` row, 0 when there is none.
    pub settings_rev: i64,
    /// The stored row is missing or was written by another compiler while
    /// the site has saved settings, so the hash here is this binary's own
    /// compilation and the row is brought up to date on first serve.
    pub needs_store: bool,
}

impl SheetRef {
    /// The sheet of `settings` and their `palette` as this binary compiles
    /// it, with no stored row behind it.
    pub fn compiled(
        settings: &ThemeSettings,
        palette: Option<&SheetPalette>,
        code: Option<FontId>,
    ) -> Self {
        Self {
            sha256: sheet_hash(&compile(settings, palette, code)),
            settings_rev: 0,
            needs_store: false,
        }
    }
}

/// The memory cache of compiled sheets, keyed by `(tenant_id, sha256)`,
/// least recently used first out. Bytes are only ever inserted under their
/// own hash and their own site, so an entry can never answer for another
/// site or other bytes. A settings save touches no entry: the new hash
/// simply misses once.
#[derive(Debug, Default)]
pub struct SheetCache {
    inner: parking_lot::Mutex<Lru>,
}

#[derive(Debug, Default)]
struct Lru {
    tick: u64,
    entries: HashMap<(Uuid, String), (u64, Bytes)>,
    order: BTreeMap<u64, (Uuid, String)>,
}

impl SheetCache {
    /// The sheet `sha256` of `tenant`, if cached; marks it used.
    pub fn get(&self, tenant: Uuid, sha256: &str) -> Option<Bytes> {
        let mut lru = self.inner.lock();
        lru.tick += 1;
        let tick = lru.tick;
        let key = (tenant, sha256.to_string());
        let (old, body) = {
            let entry = lru.entries.get_mut(&key)?;
            let old = entry.0;
            entry.0 = tick;
            (old, entry.1.clone())
        };
        lru.order.remove(&old);
        lru.order.insert(tick, key);
        Some(body)
    }

    /// Cache `body` as `tenant`'s sheet. Its hash is computed here, so an
    /// entry is always the bytes its name says.
    pub fn insert(&self, tenant: Uuid, body: Bytes) {
        let sha256 = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&body));
        let mut lru = self.inner.lock();
        lru.tick += 1;
        let tick = lru.tick;
        let key = (tenant, sha256);
        if let Some((old, _)) = lru.entries.insert(key.clone(), (tick, body)) {
            lru.order.remove(&old);
        }
        lru.order.insert(tick, key);
        while lru.entries.len() > CACHE_CAPACITY {
            let Some((_, oldest)) = lru.order.pop_first() else {
                break;
            };
            lru.entries.remove(&oldest);
        }
    }

    /// Whether `tenant`'s sheet `sha256` is cached, without marking it used.
    pub fn contains(&self, tenant: Uuid, sha256: &str) -> bool {
        self.inner
            .lock()
            .entries
            .contains_key(&(tenant, sha256.to_string()))
    }

    /// How many sheets are cached.
    pub fn len(&self) -> usize {
        self.inner.lock().entries.len()
    }

    /// Whether no sheet is cached.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A stored `theme_css` row to bring up to date with the hash this binary
/// serves (`choice::store_recompiled`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recompiled {
    pub tenant: Uuid,
    /// The theme whose `theme_css.<machine name>` row it is.
    pub theme: String,
    pub sha256: String,
    /// The `settings_rev` the compiled settings were read at.
    pub settings_rev: i64,
}

/// What `/_theme/{sha256}.css` answers.
#[derive(Debug, Clone)]
pub struct Answer {
    /// The site's current sheet.
    pub body: Bytes,
    /// `Cache-Control`: [`IMMUTABLE`] or [`PRIVATE`].
    pub cache_control: &'static str,
    /// The stored row to bring up to date, when the map marked it so and the
    /// current sheet was asked for, whether it came from the cache or not.
    pub store: Option<Recompiled>,
}

/// Answer a request for `requested` on `tenant`'s host, whose pages link
/// `entry`'s sheet of `theme` compiled from `settings` and `palette`.
pub fn answer(
    cache: &SheetCache,
    tenant: Uuid,
    theme: &str,
    settings: &Arc<ThemeSettings>,
    palette: Option<&SheetPalette>,
    code: Option<FontId>,
    entry: &SheetRef,
    requested: &str,
) -> Answer {
    let current = requested == entry.sha256;
    let body = match cache.get(tenant, &entry.sha256) {
        Some(body) => body,
        None => {
            let css = compile(settings, palette, code);
            let matches = sheet_hash(&css) == entry.sha256;
            let body = Bytes::from(css);
            cache.insert(tenant, body.clone());
            if !matches {
                // The map computes every hash from the settings it holds, so
                // this does not happen; should it, these bytes are not the
                // linked hash's and are never sent as immutable.
                return Answer {
                    body,
                    cache_control: PRIVATE,
                    store: None,
                };
            }
            body
        }
    };
    Answer {
        body,
        cache_control: if current { IMMUTABLE } else { PRIVATE },
        store: (current && entry.needs_store).then(|| Recompiled {
            tenant,
            theme: theme.to_string(),
            sha256: entry.sha256.clone(),
            settings_rev: entry.settings_rev,
        }),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::theme::settings::{LineLength, TextSize};

    fn settings(size: f64) -> Arc<ThemeSettings> {
        Arc::new(ThemeSettings {
            text_size: TextSize::from_f64(size).unwrap(),
            ..ThemeSettings::kernel_defaults()
        })
    }

    #[test]
    fn the_current_hash_is_immutable_and_any_other_private() {
        let cache = SheetCache::default();
        let site = Uuid::now_v7();
        let s = settings(1.1);
        let entry = SheetRef::compiled(&s, None, None);
        let a = answer(&cache, site, "stock", &s, None, None, &entry, &entry.sha256);
        assert_eq!(a.cache_control, IMMUTABLE);
        assert!(a.store.is_none());
        assert_eq!(
            sheet_hash(std::str::from_utf8(&a.body).unwrap()),
            entry.sha256
        );
        // Cached now: the same answer.
        let again = answer(&cache, site, "stock", &s, None, None, &entry, &entry.sha256);
        assert_eq!(again.cache_control, IMMUTABLE);
        assert_eq!(again.body, a.body);

        let other = SheetRef::compiled(&settings(1.25), None, None).sha256;
        let b = answer(&cache, site, "stock", &s, None, None, &entry, &other);
        assert_eq!(b.cache_control, PRIVATE);
        assert_eq!(b.body, a.body, "the site's own sheet, whatever was asked");
        assert!(
            !cache.contains(site, &other),
            "nothing under the asked hash"
        );
    }

    #[test]
    fn a_linked_hash_these_settings_do_not_compile_to_is_never_immutable() {
        let cache = SheetCache::default();
        let site = Uuid::now_v7();
        let s = settings(1.05);
        let stale = SheetRef {
            sha256: "0".repeat(64),
            settings_rev: 7,
            needs_store: true,
        };
        for _ in 0..2 {
            let a = answer(
                &cache,
                site,
                "harbour",
                &s,
                None,
                None,
                &stale,
                &stale.sha256,
            );
            assert_eq!(a.cache_control, PRIVATE);
            assert!(a.store.is_none(), "never stores a hash it does not serve");
            assert_eq!(
                sheet_hash(std::str::from_utf8(&a.body).unwrap()),
                SheetRef::compiled(&s, None, None).sha256
            );
            assert!(!cache.contains(site, &stale.sha256));
        }
    }

    /// A row marked out of date is stored on a request for the current
    /// sheet, from the cache as well as from a compile, and never on a
    /// request for another hash.
    #[test]
    fn an_out_of_date_row_is_stored_whether_the_sheet_is_cached_or_not() {
        let cache = SheetCache::default();
        let site = Uuid::now_v7();
        let s = settings(1.2);
        let entry = SheetRef {
            needs_store: true,
            settings_rev: 3,
            ..SheetRef::compiled(&s, None, None)
        };
        let expected = Recompiled {
            tenant: site,
            theme: "stock".into(),
            sha256: entry.sha256.clone(),
            settings_rev: 3,
        };
        let cold = answer(&cache, site, "stock", &s, None, None, &entry, &entry.sha256);
        assert_eq!(cold.cache_control, IMMUTABLE);
        assert_eq!(cold.store.as_ref(), Some(&expected));
        assert!(cache.contains(site, &entry.sha256));
        let warm = answer(&cache, site, "stock", &s, None, None, &entry, &entry.sha256);
        assert_eq!(warm.cache_control, IMMUTABLE);
        assert_eq!(
            warm.store.as_ref(),
            Some(&expected),
            "a cached sheet repairs too"
        );
        let other = answer(
            &cache,
            site,
            "stock",
            &s,
            None,
            None,
            &entry,
            &"a".repeat(64),
        );
        assert!(other.store.is_none());
        let current = SheetRef {
            needs_store: false,
            ..entry.clone()
        };
        assert!(
            answer(
                &cache,
                site,
                "stock",
                &s,
                None,
                None,
                &current,
                &current.sha256
            )
            .store
            .is_none()
        );
    }

    #[test]
    fn the_cache_is_keyed_by_site_and_bounded_least_recently_used() {
        let cache = SheetCache::default();
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let body = |i: usize| Bytes::from(format!("sheet {i}"));
        let hash = |i: usize| sheet_hash(&format!("sheet {i}"));
        cache.insert(a, body(0));
        assert!(cache.contains(a, &hash(0)));
        assert!(!cache.contains(b, &hash(0)), "another site's key");
        for i in 1..CACHE_CAPACITY {
            cache.insert(b, body(i));
        }
        assert_eq!(cache.len(), CACHE_CAPACITY);
        // Use A's entry, then add one more: B's oldest goes, not A's.
        assert!(cache.get(a, &hash(0)).is_some());
        cache.insert(b, body(CACHE_CAPACITY));
        assert_eq!(cache.len(), CACHE_CAPACITY);
        assert!(cache.contains(a, &hash(0)));
        assert!(!cache.contains(b, &hash(1)));
        assert!(cache.contains(b, &hash(2)));
    }

    /// A save on one site is a new hash for that site: it misses once and is
    /// cached under that site, and every other site's entry stays.
    #[test]
    fn a_save_on_one_site_leaves_every_other_sites_entries() {
        let cache = SheetCache::default();
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let before = settings(1.0);
        let b_entry = SheetRef::compiled(&before, None, None);
        answer(
            &cache,
            b,
            "stock",
            &before,
            None,
            None,
            &b_entry,
            &b_entry.sha256,
        );
        let a_entry = SheetRef::compiled(&before, None, None);
        answer(
            &cache,
            a,
            "stock",
            &before,
            None,
            None,
            &a_entry,
            &a_entry.sha256,
        );
        let saved = Arc::new(ThemeSettings {
            line_length: LineLength::Wide,
            ..(*before).clone()
        });
        let a_saved = SheetRef::compiled(&saved, None, None);
        let answered = answer(
            &cache,
            a,
            "stock",
            &saved,
            None,
            None,
            &a_saved,
            &a_saved.sha256,
        );
        assert_eq!(answered.cache_control, IMMUTABLE);
        assert!(cache.contains(b, &b_entry.sha256), "B's entry stays");
        assert!(cache.contains(a, &a_saved.sha256));
        assert_eq!(cache.len(), 3);
    }
}
