//! Locale service for interface string translation.
//!
//! Loads translations into an in-memory cache and provides a
//! translate() method used by the Tera t() function.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use anyhow::{Context, Result};
use dashmap::DashMap;
use sqlx::PgPool;
use tracing::info;

use crate::metrics::{CacheName, Metrics};

/// Locale translation service.
#[derive(Clone)]
pub struct LocaleService {
    pool: PgPool,
    /// In-memory translation cache: key = "language:context:source" → translation.
    cache: DashMap<String, String>,
    /// The languages loaded into the cache, which [`Self::reload`] reads again.
    languages: Arc<parking_lot::RwLock<BTreeSet<String>>>,
    /// Serializes imports, reloads and loads, so a reload that read the rows
    /// just before an import cannot put the old strings back over the new
    /// ones, and a reload cannot drop the rows a load is putting in.
    writes: Arc<tokio::sync::Mutex<()>>,
    /// Counts translation lookups: a hit when either key finds a translation,
    /// or when the language is loaded and holds none.
    metrics: Arc<Metrics>,
    /// The site's default language: what a string with no translation in the
    /// language asked for is shown in, before the English source.
    default_language: Arc<parking_lot::RwLock<String>>,
}

impl LocaleService {
    /// Create a new locale service.
    pub fn new(pool: PgPool, metrics: Arc<Metrics>) -> Self {
        Self {
            pool,
            cache: DashMap::new(),
            languages: Arc::default(),
            writes: Arc::default(),
            metrics,
            default_language: Arc::new(parking_lot::RwLock::new("en".to_string())),
        }
    }

    /// Set the site's default language, the fallback for a string that has
    /// no translation in the language asked for (`crate::i18n::translate`).
    pub fn set_default_language(&self, language: &str) {
        *self.default_language.write() = language.to_string();
    }

    /// The site's default language, as last set.
    pub fn default_language(&self) -> String {
        self.default_language.read().clone()
    }

    /// Load all translations for a language into the cache.
    pub async fn load_language(&self, language: &str) -> Result<usize> {
        let _write = self.writes.lock().await;
        self.load_holding_writes(language).await
    }

    /// [`Self::load_language`], with `writes` already held. Without it a
    /// reload between the fetch and the inserts would drop the rows just put
    /// in (its snapshot of the languages does not name this one yet), and an
    /// import there could be overwritten by the older rows; either way the
    /// language would then count as loaded without its strings.
    async fn load_holding_writes(&self, language: &str) -> Result<usize> {
        // The language counts as loaded only once every row is in the cache:
        // from then on a string it lacks is a known absence, not a gap.
        let rows = self.fetch(language).await?;

        let count = rows.len();
        for (source, translation, context) in rows {
            let key = cache_key(language, &context, &source);
            self.cache.insert(key, translation);
        }
        self.languages.write().insert(language.to_string());

        info!(language = %language, count = count, "loaded locale translations");
        Ok(count)
    }

    /// Read every loaded language again from Postgres, in place: a string
    /// added, changed or removed since it was loaded, on this server or any
    /// other, is current afterwards. Strings that did not change stay readable
    /// throughout. On a database error the cache is left as it was.
    pub async fn reload(&self) -> Result<()> {
        let _reload = self.writes.lock().await;
        let languages: Vec<String> = self.languages.read().iter().cloned().collect();
        let mut fresh = HashMap::new();
        for language in &languages {
            for (source, translation, context) in self.fetch(language).await? {
                fresh.insert(cache_key(language, &context, &source), translation);
            }
        }
        self.cache.retain(|key, _| fresh.contains_key(key));
        for (key, translation) in fresh {
            self.cache.insert(key, translation);
        }
        Ok(())
    }

    /// Every translation stored for `language`: (source, translation, context).
    async fn fetch(&self, language: &str) -> Result<Vec<(String, String, String)>> {
        sqlx::query_as("SELECT source, translation, context FROM locale_string WHERE language = $1")
            .bind(language)
            .fetch_all(&self.pool)
            .await
            .context("failed to load locale translations")
    }

    /// Load `language` unless it is loaded already: the admin renders in the
    /// viewer's chosen language, which need not be the site default the
    /// server loaded at start.
    pub async fn ensure_loaded(&self, language: &str) {
        if self.languages.read().contains(language) {
            return;
        }
        let _write = self.writes.lock().await;
        // Another request may have loaded it while this one waited.
        if self.languages.read().contains(language) {
            return;
        }
        if let Err(e) = self.load_holding_writes(language).await {
            tracing::warn!(error = %e, language, "failed to load locale translations");
        }
    }

    /// The translation of `source`, or `None` when there is none: the
    /// lookup [`crate::i18n::translate`] makes, which falls back itself.
    pub fn lookup_translation(
        &self,
        source: &str,
        context: &str,
        language: &str,
    ) -> Option<String> {
        self.count_lookup(self.lookup(source, context, language), language)
    }

    /// Translate a source string.
    ///
    /// Falls back to the source string if no translation is found.
    pub fn translate(&self, source: &str, context: &str, language: &str) -> String {
        self.count_lookup(self.lookup(source, context, language), language)
            // Return source as fallback
            .unwrap_or_else(|| source.to_string())
    }

    /// Count a lookup and pass its answer through.
    ///
    /// The cache holds every stored string of each loaded language, so for a
    /// loaded language "there is no translation" is an answer the cache gives,
    /// not a lookup it failed: the site's own language, in which no string is
    /// translated, asks it a couple of hundred times a page. That counts as a
    /// hit. Only a language not loaded yet cannot be answered, a miss.
    fn count_lookup(&self, found: Option<String>, language: &str) -> Option<String> {
        let hit = found.is_some() || self.languages.read().contains(language);
        self.metrics.count_cache(CacheName::Locale, hit);
        found
    }

    /// The translation of `source` in `context`, or without a context.
    fn lookup(&self, source: &str, context: &str, language: &str) -> Option<String> {
        let key = cache_key(language, context, source);
        if let Some(translation) = self.cache.get(&key) {
            return Some(translation.clone());
        }

        // Try without context
        if !context.is_empty() {
            let key = cache_key(language, "", source);
            if let Some(translation) = self.cache.get(&key) {
                return Some(translation.clone());
            }
        }
        None
    }

    /// Bulk insert translations from parsed .po data.
    pub async fn import_translations(
        &self,
        language: &str,
        translations: &[(String, String, String)], // (source, translation, context)
    ) -> Result<usize> {
        let _write = self.writes.lock().await;
        let mut count = 0usize;

        for (source, translation, context) in translations {
            sqlx::query(
                r#"
                INSERT INTO locale_string (id, source, translation, language, context)
                VALUES (gen_random_uuid(), $1, $2, $3, $4)
                ON CONFLICT (source, language, context) DO UPDATE SET translation = $2
                "#,
            )
            .bind(source)
            .bind(translation)
            .bind(language)
            .bind(context)
            .execute(&self.pool)
            .await
            .context("failed to import translation")?;

            // Update cache
            let key = cache_key(language, context, source);
            self.cache.insert(key, translation.clone());
            count += 1;
        }

        crate::cache::generation::bump(crate::cache::generation::CacheKind::Locale);
        info!(language = %language, count = count, "imported translations");
        Ok(count)
    }

    /// Clear the translation cache.
    pub fn clear_cache(&self) {
        self.cache.clear();
        self.languages.write().clear();
    }
}

/// Build a cache key from language, context, and source.
///
/// Uses null byte separator (`\0`) to prevent collisions when source or
/// context strings contain colons (e.g., "12:00" as a source string).
fn cache_key(language: &str, context: &str, source: &str) -> String {
    format!("{language}\0{context}\0{source}")
}

impl std::fmt::Debug for LocaleService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocaleService")
            .field("cache_size", &self.cache.len())
            .finish()
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Helper: test translation lookup against a plain DashMap cache.
    fn translate(
        cache: &DashMap<String, String>,
        source: &str,
        context: &str,
        language: &str,
    ) -> String {
        let key = cache_key(language, context, source);
        if let Some(translation) = cache.get(&key) {
            return translation.clone();
        }
        if !context.is_empty() {
            let key = cache_key(language, "", source);
            if let Some(translation) = cache.get(&key) {
                return translation.clone();
            }
        }
        source.to_string()
    }

    #[test]
    fn cache_key_format() {
        assert_eq!(cache_key("fr", "", "Hello"), "fr\0\0Hello");
        assert_eq!(cache_key("fr", "menu", "Hello"), "fr\0menu\0Hello");
    }

    #[test]
    fn cache_key_no_collision_with_colons() {
        // Source strings containing colons should not collide
        let k1 = cache_key("en", "", "12:00");
        let k2 = cache_key("en", "12", "00");
        assert_ne!(k1, k2);
    }

    #[test]
    fn translate_returns_source_when_no_translation() {
        let cache = DashMap::new();
        assert_eq!(translate(&cache, "Hello", "", "en"), "Hello");
    }

    #[test]
    fn translate_returns_cached_translation() {
        let cache = DashMap::new();
        cache.insert("fr\0\0Hello".to_string(), "Bonjour".to_string());
        assert_eq!(translate(&cache, "Hello", "", "fr"), "Bonjour");
    }

    #[test]
    fn translate_context_fallback() {
        let cache = DashMap::new();
        cache.insert("fr\0\0Save".to_string(), "Enregistrer".to_string());
        assert_eq!(translate(&cache, "Save", "form", "fr"), "Enregistrer");
    }

    /// A service with nothing loaded, over a pool that never connects.
    fn service() -> (LocaleService, Arc<Metrics>) {
        // A short acquire timeout, so a load against the dead address fails at once.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(500))
            .connect_lazy("postgres://nobody@127.0.0.1:1/none")
            .expect("the url parses; no connection is made");
        let metrics = Arc::new(Metrics::new());
        (LocaleService::new(pool, metrics.clone()), metrics)
    }

    /// The `locale` series' hits and misses, as the metrics page shows them.
    fn locale_counts(metrics: &Metrics) -> (u64, u64) {
        let output = metrics.encode();
        let read = |name: &str| {
            let prefix = format!("{name}{{cache=\"locale\"}} ");
            output
                .lines()
                .find_map(|l| l.strip_prefix(&prefix))
                .and_then(|n| n.trim().parse().ok())
                .unwrap_or_else(|| panic!("no {name} for locale in {output}"))
        };
        (read("cache_hits_total"), read("cache_misses_total"))
    }

    /// The cache holds every string of a loaded language, so a string it has
    /// no translation for is answered (there is none), not missed: a site in
    /// English asks this hundreds of times a page.
    #[tokio::test]
    async fn no_translation_in_a_loaded_language_is_a_hit() {
        let (service, metrics) = service();
        service.languages.write().insert("en".to_string());

        assert_eq!(service.translate("Search", "", "en"), "Search");
        assert_eq!(service.lookup_translation("Search", "form", "en"), None);
        assert_eq!(locale_counts(&metrics), (2, 0));
    }

    /// A language nothing loaded cannot answer, which is a miss; a string it
    /// does hold is a hit.
    #[tokio::test]
    async fn a_language_not_loaded_misses_and_a_translation_hits() {
        let (service, metrics) = service();
        assert_eq!(service.translate("Search", "", "fr"), "Search");
        assert_eq!(locale_counts(&metrics), (0, 1));

        service.languages.write().insert("fr".to_string());
        service
            .cache
            .insert(cache_key("fr", "", "Search"), "Chercher".to_string());
        assert_eq!(service.translate("Search", "", "fr"), "Chercher");
        assert_eq!(locale_counts(&metrics), (1, 1));
    }

    /// A load waits for a reload or an import in progress, so neither can
    /// interleave with its fetch and inserts: here the load would otherwise
    /// fail against the dead pool within its 500 ms acquire timeout.
    #[tokio::test]
    async fn a_load_waits_for_a_reload_or_an_import_in_progress() {
        let (service, _metrics) = service();
        let reload = service.writes.lock().await;
        let waited = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            service.load_language("en"),
        )
        .await;
        assert!(waited.is_err(), "the load went ahead: {waited:?}");
        let waited = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            service.ensure_loaded("en"),
        )
        .await;
        assert!(waited.is_err(), "ensure_loaded went ahead");
        drop(reload);
        assert!(service.load_language("en").await.is_err());
    }

    /// A load that fails leaves the language unloaded, so a string the cache
    /// lacks stays a miss and the next request retries; clearing the cache
    /// forgets the languages with the strings.
    #[tokio::test]
    async fn a_failed_load_or_a_cleared_cache_does_not_count_absence_as_a_hit() {
        let (service, metrics) = service();
        assert!(service.load_language("en").await.is_err());
        assert!(!service.languages.read().contains("en"));
        assert_eq!(service.translate("Search", "", "en"), "Search");
        assert_eq!(locale_counts(&metrics), (0, 1));

        service.languages.write().insert("en".to_string());
        service.clear_cache();
        assert_eq!(service.translate("Search", "", "en"), "Search");
        assert_eq!(locale_counts(&metrics), (0, 2));
    }
}
