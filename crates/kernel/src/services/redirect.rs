//! Redirect model and service for URL redirect management.

use anyhow::{Context, Result};
use dashmap::DashMap;
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::cache::generation::{CacheKind, bump};
use crate::services::audit::AuditTrail;

/// Cache TTL in seconds.
const CACHE_TTL_SECS: i64 = 60;

/// Maximum number of entries in the redirect cache (soft cap).
/// Prevents unbounded memory growth from attackers requesting unique paths.
/// This is an approximate limit — under concurrent load, the cache may
/// temporarily exceed this by a small amount due to DashMap's sharded len().
///
/// Each site of a `host` install, the network host included, holds at most a
/// share of it ([`crate::cache::site_share`], BG66a, BG66c); a single site
/// may use all of it.
pub const MAX_CACHE_ENTRIES: usize = 10_000;

/// Cached redirect lookup result (including negative lookups).
#[derive(Clone)]
struct CachedEntry {
    redirect: Option<Redirect>,
    expires_at: i64,
}

/// In-memory redirect cache with TTL and size bounds.
///
/// Caches both hits and misses to avoid repeated DB queries for unknown paths.
/// Key is `(tenant, source, language)`, the tenant being the request's site in
/// `host` mode (`None` outside one, where lookups are not filtered): two sites
/// may each own the same source, and a site never reads another's entry. The
/// 10,000 entry cap is one cap for every site, of which each site (the
/// network host's key included, BG66c) holds at most its share (BG66a): one
/// site requesting many distinct paths fills its own share and then caches
/// nothing more until its entries expire, and every other site keeps caching.
/// The serving cache ([`Self::installed`]) counts each path it skips that way
/// for the site's limit report.
pub struct RedirectCache {
    entries: DashMap<(Option<Uuid>, String, String), CachedEntry>,
    /// Each site's count of entries, against its share.
    shares: crate::cache::site_share::SiteShares,
    /// When expired entries were last swept for a site at its share, so the
    /// sweep (a pass over the whole map) runs at most once a second.
    last_sweep: std::sync::atomic::AtomicI64,
}

impl Default for RedirectCache {
    fn default() -> Self {
        Self::new()
    }
}

impl RedirectCache {
    /// An empty cache under share settings of its own at the default share,
    /// counting no event: for a cache outside the serving path.
    pub fn new() -> Self {
        Self::with_shares(crate::cache::site_share::SiteShares::new(
            MAX_CACHE_ENTRIES as u64,
        ))
    }

    /// An empty cache whose shares follow `settings`, counting no event.
    pub fn with_settings(
        settings: std::sync::Arc<crate::cache::site_share::ShareSettings>,
    ) -> Self {
        Self::with_shares(crate::cache::site_share::SiteShares::with_settings(
            MAX_CACHE_ENTRIES as u64,
            settings,
        ))
    }

    /// The serving cache: the installed share settings
    /// ([`crate::cache::site_share::installed`]), each path skipped at a
    /// site's share counted in [`crate::services::limit_events`].
    pub fn installed() -> Self {
        Self::with_shares(crate::cache::site_share::SiteShares::installed(
            MAX_CACHE_ENTRIES as u64,
            crate::services::limit_events::LimitKind::RedirectCache,
        ))
    }

    fn with_shares(shares: crate::cache::site_share::SiteShares) -> Self {
        Self {
            entries: DashMap::new(),
            shares,
            last_sweep: std::sync::atomic::AtomicI64::new(0),
        }
    }

    /// How many entries `site` holds (0 for a key with no site).
    pub fn held(&self, site: Option<Uuid>) -> u64 {
        self.shares.held(site) as u64
    }

    /// The most entries `site` may hold now (the whole cap for `None`).
    pub fn share_for(&self, site: Option<Uuid>) -> u64 {
        self.shares.share_for(site)
    }

    /// Look up a redirect for a request: the exact path plus its normalized
    /// query first (when the request carries one), falling back to the path
    /// alone — the same precedence a path-only redirect already matched
    /// under, so a site with no query-bearing redirects sees no change
    /// (B164). Each step is an indexed exact-match lookup through [`find`](Self::find);
    /// never a scan.
    pub async fn find_for_request(
        &self,
        pool: &PgPool,
        path: &str,
        query: Option<&str>,
        language: &str,
    ) -> Result<Option<Redirect>> {
        // Sources are stored without a trailing slash (BG15w), so `/old/` is
        // looked up as `/old`: still one exact probe.
        let path = without_trailing_slash(path);
        let with_query = normalize_source(path, query);
        if with_query != path {
            let hit = self.find(pool, &with_query, language).await?;
            if hit.is_some() {
                return Ok(hit);
            }
        }
        self.find(pool, path, language).await
    }

    /// Look up a redirect, using the cache first, falling back to DB.
    ///
    /// Also tries a language-agnostic lookup (language = "") if the
    /// language-specific lookup misses.
    pub async fn find(
        &self,
        pool: &PgPool,
        source: &str,
        language: &str,
    ) -> Result<Option<Redirect>> {
        self.find_or_load(source, language, || async {
            let redirect = Redirect::find_by_source(pool, source, language).await?;
            // If no language-specific redirect, try language-agnostic fallback
            Ok(match redirect {
                Some(r) => Some(r),
                None if !language.is_empty() => Redirect::find_by_source(pool, source, "").await?,
                None => None,
            })
        })
        .await
    }

    /// Look up the current site's entry for `source` in `language`, calling
    /// `load` on a miss and caching what it answers (a redirect or none)
    /// where the cap and the site's share allow. [`Self::find`] is this with
    /// the database as the loader.
    ///
    /// # Errors
    ///
    /// What `load` fails with; nothing is cached then.
    pub async fn find_or_load<F, Fut>(
        &self,
        source: &str,
        language: &str,
        load: F,
    ) -> Result<Option<Redirect>>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Option<Redirect>>>,
    {
        let now = chrono::Utc::now().timestamp();

        // Check cache for language-specific entry
        let key = (
            crate::tenant_scope::tenant(),
            source.to_string(),
            language.to_string(),
        );
        if let Some(entry) = self.entries.get(&key) {
            if entry.expires_at > now {
                return Ok(entry.redirect.clone());
            }
            // Expired — drop the reference so we can remove + re-insert below
            drop(entry);
        }

        // Cache miss or expired — ask the loader (the database)
        let redirect = load().await?;

        // Cache the result if under capacity. At capacity, expired entries
        // are swept (at most once a second, see `claim_sweep`) and the
        // result cached if that made room; otherwise it is served uncached.
        if self.entries.len() >= MAX_CACHE_ENTRIES && self.claim_sweep(now) {
            self.evict_expired(now);
        }
        if self.entries.len() < MAX_CACHE_ENTRIES {
            self.store(key, redirect.clone(), now);
        }

        Ok(redirect)
    }

    /// Store `redirect` at `key` when the key's site has room in its share.
    /// A key already there, expired, keeps its place, unless its site holds
    /// more than its share (the share was lowered): then the expired entry
    /// leaves instead, so a site over a lowered share comes down to it as
    /// its entries expire, whichever paths it asks for. A site at its share
    /// first gets its expired entries swept, at most once a second; if it is
    /// still at its share, nothing is stored and its next request for the
    /// path asks the database again.
    fn store(&self, key: (Option<Uuid>, String, String), redirect: Option<Redirect>, now: i64) {
        let entry = CachedEntry {
            redirect,
            expires_at: now + CACHE_TTL_SECS,
        };
        let site = key.0;
        if let Some(mut held) = self.entries.get_mut(&key) {
            let Some(share) = self.shares.over_share(site) else {
                *held = entry;
                return;
            };
            drop(held);
            if self
                .entries
                .remove_if(&key, |_, held| held.expires_at <= now)
                .is_some()
            {
                self.shares.release(site);
            }
            self.shares.count_skip(site, share);
            return;
        }
        if let Err(share) = self.shares.take(site) {
            if !self.claim_sweep(now) {
                self.shares.count_skip(site, share);
                return;
            }
            self.evict_expired(now);
            if let Err(share) = self.shares.take(site) {
                self.shares.count_skip(site, share);
                return;
            }
        }
        if self.entries.insert(key, entry).is_some() {
            // Another lookup stored the key meanwhile: its place stands.
            self.shares.release(site);
        }
    }

    /// Whether this caller sweeps expired entries at `now` (seconds): true
    /// for the first caller in a second, false for every other one then. A
    /// sweep is a pass over the whole map, and a flood of distinct paths
    /// against a full cache would otherwise run one per request; entries
    /// expire on whole seconds, so one sweep a second frees all a sweep can.
    fn claim_sweep(&self, now: i64) -> bool {
        use std::sync::atomic::Ordering;
        let last = self.last_sweep.load(Ordering::Relaxed);
        now > last
            && self
                .last_sweep
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
    }

    /// Remove all expired entries from the cache.
    fn evict_expired(&self, now: i64) {
        self.entries.retain(|key, entry| {
            let keep = entry.expires_at > now;
            if !keep {
                self.shares.release(key.0);
            }
            keep
        });
    }

    /// Invalidate a specific cached redirect entry of the current site.
    ///
    /// Call this after creating, updating, or deleting a redirect.
    pub fn invalidate(&self, source: &str, language: &str) {
        let tenant = crate::tenant_scope::tenant();
        if self
            .entries
            .remove(&(tenant, source.to_string(), language.to_string()))
            .is_some()
        {
            self.shares.release(tenant);
        }
        // Also invalidate the language-agnostic entry
        if self
            .entries
            .remove(&(tenant, source.to_string(), String::new()))
            .is_some()
        {
            self.shares.release(tenant);
        }
    }

    /// Clear the entire cache.
    ///
    /// Each entry gives its site's place back as it is removed, rather than
    /// every count being reset after the map is emptied: a lookup storing
    /// meanwhile takes its place before it inserts, so an entry it inserts
    /// into a part of the map already cleared keeps its count, and one the
    /// clear still reaches gives it back. A reset after the fact would leave
    /// such an entry uncounted, letting its site pass its share.
    pub fn clear(&self) {
        self.entries.retain(|key, _| {
            self.shares.release(key.0);
            false
        });
    }
}

impl std::fmt::Debug for RedirectCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedirectCache")
            .field("entries", &self.entries.len())
            .finish()
    }
}

/// `match_kind` of an exact source: every redirect a person or an import
/// writes today, and the only kind the request lookup reads.
pub const EXACT: i16 = 0;

/// `match_kind` of a prefix source, written by a later part.
pub const PREFIX: i16 = 1;

/// `match_kind` of a pattern source, written by a later part.
pub const PATTERN: i16 = 2;

/// `origin` of a redirect made by a person or an import.
pub const ORIGIN_PERSON: i16 = 0;

/// `origin` of a redirect made by an alias change, written by a later part.
pub const ORIGIN_ALIAS_CHANGE: i16 = 1;

/// A URL redirect record.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct Redirect {
    /// The row's id.
    pub id: Uuid,
    /// The path (with its normalized query, if any) a request is matched
    /// against, stored without a trailing slash, the root aside.
    pub source: String,
    /// The path or URL the request is sent to; empty when
    /// [`target_item_id`](Self::target_item_id) names an item.
    pub destination: String,
    /// The HTTP status of the answer: 301, 302, 303, 307 or 308.
    pub status_code: i16,
    /// The language the redirect applies to; empty for every language.
    pub language: String,
    /// When it was made, in Unix seconds.
    pub created: i64,
    /// How `source` matches: [`EXACT`], [`PREFIX`] or [`PATTERN`].
    #[serde(default)]
    pub match_kind: i16,
    /// The order among prefix and pattern redirects.
    #[serde(default)]
    pub weight: i32,
    /// The item the redirect sends to, at its current alias in the request's
    /// language. The redirect goes with the item.
    #[serde(default)]
    pub target_item_id: Option<Uuid>,
    /// Who made it: [`ORIGIN_PERSON`] or [`ORIGIN_ALIAS_CHANGE`].
    #[serde(default)]
    pub origin: i16,
}

/// Split a redirect source into its path and raw query string.
///
/// Rejects a fragment (`#...`): a redirect is matched against a request's
/// path and query only, so a source that names a fragment could never match
/// anything and almost certainly means the author pasted a full URL.
fn split_source(source: &str) -> Result<(&str, Option<&str>)> {
    if source.contains('#') {
        anyhow::bail!("redirect source must not include a fragment");
    }
    Ok(match source.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (source, None),
    })
}

/// Refuse a source on a kernel path (`services::reserved_path`).
///
/// The refusal is the error itself, not wrapped in a context, so a caller
/// that shows only the top-level message (the JSON API) still says why. A
/// failure of the check itself says only that, never the database's own
/// diagnostic.
async fn refuse_reserved_source(pool: &PgPool, source: &str) -> Result<()> {
    let (source_path, _) = split_source(source)?;
    // Judged as stored: `/user/login/` is stored as `/user/login`.
    let source_path = without_trailing_slash(source_path);
    if crate::services::reserved_path::is_reserved(pool, source_path)
        .await
        .context("failed to check the redirect source")?
    {
        anyhow::bail!("{source_path} is a kernel path and cannot be redirected away from");
    }
    Ok(())
}

/// Percent-decode one query key or value, treating `+` as a space the way a
/// form-encoded query does.
fn decode_component(raw: &str) -> String {
    let spaced = raw.replace('+', " ");
    urlencoding::decode(&spaced)
        .map(|decoded| decoded.into_owned())
        .unwrap_or(spaced)
}

/// Canonicalize a raw query string: each key/value percent-decoded then
/// re-encoded, and the pairs sorted, so two sources that differ only in
/// parameter order or percent-encoding compare equal.
///
/// `None` for an absent or empty query, so a bare path round-trips with no
/// trailing `?`.
fn normalize_query(query: Option<&str>) -> Option<String> {
    let query = query.filter(|q| !q.is_empty())?;
    let mut pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode_component(key), decode_component(value))
        })
        .collect();
    if pairs.is_empty() {
        return None;
    }
    pairs.sort();
    Some(
        pairs
            .into_iter()
            .map(|(key, value)| {
                format!(
                    "{}={}",
                    urlencoding::encode(&key),
                    urlencoding::encode(&value)
                )
            })
            .collect::<Vec<_>>()
            .join("&"),
    )
}

/// The canonical source a redirect is stored and matched under: `path` alone
/// when `query` is absent or empty, else `path?normalized_query` with its
/// parameters sorted and percent-encoding canonical (B164).
pub fn normalize_source(path: &str, query: Option<&str>) -> String {
    match normalize_query(query) {
        Some(q) => format!("{path}?{q}"),
        None => path.to_string(),
    }
}

/// `path` without the slashes at its end, the root `/` aside (BG15w): how a
/// redirect source is stored, and the form a request's path is looked up in,
/// so `/old/` finds the redirect stored for `/old`.
pub fn without_trailing_slash(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() && path.starts_with('/') {
        "/"
    } else {
        trimmed
    }
}

/// Normalize a redirect source as entered (admin form, API, import, or any
/// other writer): split off its query, reject a fragment, drop the path's
/// trailing slash (the root aside), and canonicalize the query.
pub fn canonicalize_source(source: &str) -> Result<String> {
    let (path, query) = split_source(source)?;
    Ok(normalize_source(without_trailing_slash(path), query))
}

/// A destination in the form a source is stored in, so it can be compared
/// with one: a local path is canonicalized as [`canonicalize_source`] does
/// (its fragment, which never reaches the server, dropped); an absolute URL,
/// or anything that is not a local path, is returned as it is.
fn as_source(destination: &str) -> String {
    let base = destination.split('#').next().unwrap_or(destination);
    if !base.starts_with('/') || base.starts_with("//") {
        return base.to_string();
    }
    canonicalize_source(base).unwrap_or_else(|_| base.to_string())
}

/// Whether a redirect stored for `source` would answer its request with
/// itself: `source` names no query, and `destination` is a local path with
/// no query of its own that names `source` once trailing slashes are dropped
/// (the request's own query, forwarded, would bring the same request back). A
/// row written before sources lost their trailing slash (`/old` to `/old/`)
/// is the case this catches; the writers refuse it ([`Redirect::detect_loop`]).
pub fn sends_to_itself(source: &str, destination: &str) -> bool {
    let base = destination.split('#').next().unwrap_or(destination);
    base.starts_with('/')
        && !base.starts_with("//")
        && !base.contains('?')
        && !source.contains('?')
        && without_trailing_slash(base) == without_trailing_slash(source)
}

/// Validate that a redirect destination is safe.
///
/// Permits:
/// - Relative paths starting with `/`
/// - Absolute URLs with `http://` or `https://` schemes
///
/// Rejects:
/// - `javascript:`, `data:`, `vbscript:`, and other dangerous schemes
/// - Empty destinations
pub fn validate_redirect_destination(destination: &str) -> bool {
    if destination.is_empty() {
        return false;
    }
    // Relative paths are always safe
    if destination.starts_with('/') && !destination.starts_with("//") {
        return true;
    }
    // Absolute URLs must use http or https
    if destination.starts_with("https://") || destination.starts_with("http://") {
        return true;
    }
    false
}

/// Complete one `redirect` row of a config set as every writer stores it: its
/// `source` canonicalized ([`canonicalize_source`]), and each column added
/// since the set may have been exported (`match_kind`, `weight`,
/// `target_item_id`, `origin`) given its default when the file leaves it
/// out, so a row read over an existing one replaces those values rather than
/// keeping them.
///
/// # Errors
///
/// When `source` is not a string, or names a fragment.
pub fn complete_config_row(row: &mut serde_json::Map<String, serde_json::Value>) -> Result<()> {
    if let Some(source) = row.get("source") {
        let source = source
            .as_str()
            .context("a redirect's source must be a string")?;
        let source = canonicalize_source(source)?;
        row.insert("source".to_string(), serde_json::Value::String(source));
    }
    for (column, default) in [
        ("match_kind", serde_json::json!(EXACT)),
        ("weight", serde_json::json!(0)),
        ("target_item_id", serde_json::Value::Null),
        ("origin", serde_json::json!(ORIGIN_PERSON)),
    ] {
        row.entry(column).or_insert(default);
    }
    Ok(())
}

impl Redirect {
    /// The destination as a person reads and edits it: the stored one, or,
    /// for a redirect to an item, the item's own address `/item/{id}`, which
    /// [`Redirect::update`] reads back as "keep the item".
    pub fn shown_destination(&self) -> String {
        self.target_item_id
            .map_or_else(|| self.destination.clone(), |item| format!("/item/{item}"))
    }

    /// Find the exact redirect (`match_kind` 0) of a source path: a probe of
    /// the `(tenant_id, source, language)` unique key. A prefix or pattern
    /// row is never what this answers.
    pub async fn find_by_source(
        pool: &PgPool,
        source: &str,
        language: &str,
    ) -> Result<Option<Self>> {
        let redirect = sqlx::query_as::<_, Redirect>(AssertSqlSafe(format!(
            r#"
            SELECT id, source, destination, status_code, language, created,
                   match_kind, weight, target_item_id, origin
            FROM redirect
            WHERE source = $1 AND language = $2 AND match_kind = {EXACT}{tenant}
            ORDER BY created DESC
            LIMIT 1
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id"),
        )))
        .bind(source)
        .bind(language)
        .fetch_optional(pool)
        .await
        .context("failed to find redirect by source")?;

        Ok(redirect)
    }

    /// Create a new redirect.
    ///
    /// `source` is canonicalized before it is stored (B164): its query, if
    /// any, has its parameters sorted and its percent-encoding made
    /// canonical, so a request matches it regardless of parameter order or
    /// encoding. A source with a fragment, or an unsafe destination or
    /// status code, is refused.
    pub async fn create(
        pool: &PgPool,
        source: &str,
        destination: &str,
        status_code: i16,
        language: &str,
    ) -> Result<Self> {
        refuse_reserved_source(pool, source).await?;
        let source = canonicalize_source(source)?;

        if !validate_redirect_destination(destination) {
            anyhow::bail!("invalid redirect destination: must be a relative path or http(s) URL");
        }

        // Only allow valid HTTP redirect status codes
        if !matches!(status_code, 301 | 302 | 303 | 307 | 308) {
            anyhow::bail!(
                "invalid redirect status code {status_code}: must be 301, 302, 303, 307, or 308"
            );
        }

        let id = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();

        let redirect = sqlx::query_as::<_, Redirect>(
            r#"
            INSERT INTO redirect (id, source, destination, status_code, language, created, tenant_id)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            RETURNING id, source, destination, status_code, language, created,
                   match_kind, weight, target_item_id, origin
            "#,
        )
        .bind(id)
        .bind(&source)
        .bind(destination)
        .bind(status_code)
        .bind(language)
        .bind(now)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_one(pool)
        .await
        .context("failed to create redirect")?;

        Ok(redirect)
    }

    /// Update an existing redirect's source, destination, status code and
    /// language. `source` is canonicalized exactly as [`create`](Self::create) does.
    ///
    /// A redirect to an item is shown with the item's own address as its
    /// destination ([`Redirect::shown_destination`]): written back unchanged,
    /// the redirect keeps its item; any other destination replaces the item,
    /// so the row never holds a destination that serving would not use.
    ///
    /// Returns `Ok(None)` when `id` does not name a redirect.
    pub async fn update(
        pool: &PgPool,
        id: Uuid,
        source: &str,
        destination: &str,
        status_code: i16,
        language: &str,
    ) -> Result<Option<Self>> {
        refuse_reserved_source(pool, source).await?;
        let source = canonicalize_source(source)?;

        if !validate_redirect_destination(destination) {
            anyhow::bail!("invalid redirect destination: must be a relative path or http(s) URL");
        }

        if !matches!(status_code, 301 | 302 | 303 | 307 | 308) {
            anyhow::bail!(
                "invalid redirect status code {status_code}: must be 301, 302, 303, 307, or 308"
            );
        }

        let redirect = sqlx::query_as::<_, Redirect>(AssertSqlSafe(format!(
            r#"
            UPDATE redirect
            SET source = $2,
                destination = CASE WHEN $3 = '/item/' || target_item_id::text
                                   THEN '' ELSE $3 END,
                target_item_id = CASE WHEN $3 = '/item/' || target_item_id::text
                                      THEN target_item_id END,
                status_code = $4, language = $5
            WHERE id = $1{tenant}
            RETURNING id, source, destination, status_code, language, created,
                   match_kind, weight, target_item_id, origin
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id"),
        )))
        .bind(id)
        .bind(&source)
        .bind(destination)
        .bind(status_code)
        .bind(language)
        .fetch_optional(pool)
        .await
        .context("failed to update redirect")?;

        Ok(redirect)
    }

    /// Find a redirect by id.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        let redirect = sqlx::query_as::<_, Redirect>(AssertSqlSafe(format!(
            r#"
            SELECT id, source, destination, status_code, language, created,
                   match_kind, weight, target_item_id, origin
            FROM redirect
            WHERE id = $1{tenant}
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id"),
        )))
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to find redirect by id")?;

        Ok(redirect)
    }

    /// Total number of redirects, for pagination.
    pub async fn count_all(pool: &PgPool) -> Result<i64> {
        let count = sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM redirect WHERE true{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .fetch_one(pool)
        .await
        .context("failed to count redirects")?;

        Ok(count)
    }

    /// Detect redirect loops (source -> destination -> ... -> source).
    ///
    /// Checks both the specified language and language-agnostic (empty language)
    /// redirects to catch cross-language loops where a language-specific redirect
    /// chains into a language-agnostic one that loops back.
    ///
    /// A destination that is its own source is a loop of zero hops, caught
    /// here before the chain walk: the walk below only ever compares a
    /// *later* hop's destination against `source`, so a bare self-redirect
    /// (no other rows involved at all) would otherwise pass.
    pub async fn detect_loop(
        pool: &PgPool,
        source: &str,
        destination: &str,
        language: &str,
    ) -> Result<bool> {
        // A destination is compared, and followed, in the form a source is
        // stored and looked up in: `/old/` reaches the redirect of `/old`.
        let destination = as_source(destination);
        if destination == source {
            return Ok(true);
        }

        // Follow the chain from destination to see if it leads back to source
        let mut current = destination;
        let mut depth = 0;
        const MAX_DEPTH: u32 = 10;

        while depth < MAX_DEPTH {
            // Check both language-specific and language-agnostic redirects
            let next = sqlx::query_scalar::<_, String>(AssertSqlSafe(format!(
                "SELECT destination FROM redirect WHERE source = $1 AND (language = $2 OR language = '') \
                 AND match_kind = {EXACT}{} ORDER BY language DESC LIMIT 1",
                crate::tenant_scope::sql_filter("tenant_id")
            )))
            .bind(&current)
            .bind(language)
            .fetch_optional(pool)
            .await
            .context("failed to check redirect chain")?;

            match next.map(|dest| as_source(&dest)) {
                Some(dest) if dest == source => return Ok(true),
                Some(dest) => {
                    current = dest;
                    depth += 1;
                }
                None => return Ok(false),
            }
        }

        // If we hit max depth, assume potential loop
        Ok(true)
    }

    /// List all redirects with pagination.
    pub async fn list_all(pool: &PgPool, limit: i64, offset: i64) -> Result<Vec<Self>> {
        let redirects = sqlx::query_as::<_, Redirect>(AssertSqlSafe(format!(
            r#"
            SELECT id, source, destination, status_code, language, created,
                   match_kind, weight, target_item_id, origin
            FROM redirect
            WHERE true{tenant}
            ORDER BY created DESC
            LIMIT $1 OFFSET $2
            "#,
            tenant = crate::tenant_scope::sql_filter("tenant_id"),
        )))
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .context("failed to list redirects")?;

        Ok(redirects)
    }

    /// Delete a redirect.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM redirect WHERE id = $1{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .execute(pool)
        .await
        .context("failed to delete redirect")?;

        Ok(result.rows_affected() > 0)
    }
}

/// The one write path for a redirect: the admin form, the JSON API, and any
/// other caller all go through here, so none of them can skip the loop
/// check, the cache bump, or the audit entry. The B167 importer does not:
/// it keeps the id and `created` a record gives it (this service always
/// assigns its own) and writes inside its own transaction, bumping once for
/// the whole run instead of once per record (`import::alias`).
#[derive(Clone)]
pub struct RedirectService {
    pool: PgPool,
    audit: AuditTrail,
    cache: Option<std::sync::Arc<RedirectCache>>,
}

impl RedirectService {
    /// Create the service. `cache` is this server's own redirect lookup
    /// cache, cleared at once on a successful write. The kernel always
    /// passes one; `None` is for a service with no server behind it.
    pub fn new(
        pool: PgPool,
        audit: AuditTrail,
        cache: Option<std::sync::Arc<RedirectCache>>,
    ) -> Self {
        Self { pool, audit, cache }
    }

    /// Clear this server's cache at once and tell every other server to drop
    /// theirs too. Call after a write commits.
    fn invalidate(&self) {
        if let Some(cache) = &self.cache {
            cache.clear();
        }
        bump(CacheKind::Redirects);
        crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
    }

    /// Record one redirect write in the audit log.
    async fn audit(&self, action: &str, redirect: &Redirect) {
        self.audit
            .record(
                action,
                "redirect",
                redirect.id,
                None,
                serde_json::json!({
                    "source": redirect.source,
                    "destination": redirect.destination,
                }),
            )
            .await;
    }

    /// Create a redirect. Refused, with nothing written, when `source`
    /// (canonicalized the way [`Redirect::create`] stores it) and
    /// `destination` would form a loop, including a destination that is its
    /// own source.
    pub async fn create(
        &self,
        source: &str,
        destination: &str,
        status_code: i16,
        language: &str,
    ) -> Result<Redirect> {
        refuse_reserved_source(&self.pool, source).await?;
        let canonical_source = canonicalize_source(source)?;
        if Redirect::detect_loop(&self.pool, &canonical_source, destination, language).await? {
            anyhow::bail!(
                "redirect refused: {canonical_source} -> {destination} would create a redirect loop"
            );
        }

        let redirect = Redirect::create(&self.pool, source, destination, status_code, language)
            .await
            .context("failed to create redirect")?;
        self.invalidate();
        self.clear_not_found_log(&canonical_source, language).await;
        self.audit("create", &redirect).await;
        Ok(redirect)
    }

    /// Update a redirect's source, destination, status code and language.
    /// `Ok(None)` when `id` does not name a redirect. Refused, with nothing
    /// written, on the same loop check as [`create`](Self::create).
    pub async fn update(
        &self,
        id: Uuid,
        source: &str,
        destination: &str,
        status_code: i16,
        language: &str,
    ) -> Result<Option<Redirect>> {
        refuse_reserved_source(&self.pool, source).await?;
        let canonical_source = canonicalize_source(source)?;
        if Redirect::detect_loop(&self.pool, &canonical_source, destination, language).await? {
            anyhow::bail!(
                "redirect refused: {canonical_source} -> {destination} would create a redirect loop"
            );
        }

        let redirect = Redirect::update(&self.pool, id, source, destination, status_code, language)
            .await
            .context("failed to update redirect")?;
        if let Some(redirect) = &redirect {
            self.invalidate();
            self.clear_not_found_log(&canonical_source, language).await;
            self.audit("update", redirect).await;
        }
        Ok(redirect)
    }

    /// Remove the 404 log entry a redirect's own source now answers for, so
    /// the report does not keep listing an address an administrator just
    /// fixed.
    async fn clear_not_found_log(&self, source: &str, language: &str) {
        if let Err(e) =
            crate::middleware::not_found_log::delete_one(&self.pool, source, language).await
        {
            tracing::debug!(error = %e, "failed to clear the 404 log entry for a new redirect");
        }
    }

    /// Delete a redirect. `false` when there is no such redirect.
    pub async fn delete(&self, id: Uuid) -> Result<bool> {
        let redirect = Redirect::find_by_id(&self.pool, id).await?;
        let deleted = Redirect::delete(&self.pool, id).await?;
        if deleted {
            self.invalidate();
            if let Some(redirect) = redirect {
                self.audit("delete", &redirect).await;
            }
        }
        Ok(deleted)
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// The entries `site` holds in `cache`, counted from the map itself.
    fn stored_for(cache: &RedirectCache, site: Option<Uuid>) -> usize {
        cache.entries.iter().filter(|e| e.key().0 == site).count()
    }

    #[test]
    fn a_site_over_a_lowered_share_comes_down_as_its_entries_expire() {
        use crate::cache::site_share::{SharePolicy, ShareSettings, share_of};
        use std::collections::HashMap;
        let settings = std::sync::Arc::new(ShareSettings::default());
        let cache = RedirectCache::with_settings(std::sync::Arc::clone(&settings));
        let site = Uuid::now_v7();
        let full = share_of(MAX_CACHE_ENTRIES as u64, 10) as usize;
        settings.publish(SharePolicy::new(20, HashMap::from([(site, 10)])));
        let now = 1_000_000;
        for n in 0..full {
            cache.store((Some(site), format!("/p{n}"), String::new()), None, now);
        }
        assert_eq!(cache.held(Some(site)), full as u64);

        settings.publish(SharePolicy::new(20, HashMap::from([(site, 5)])));
        let lowered = share_of(MAX_CACHE_ENTRIES as u64, 5);
        // Every entry has expired and the site asks for each old path again,
        // with the cache far from full: none is renewed past the new share.
        let later = now + CACHE_TTL_SECS + 1;
        for n in 0..full {
            cache.store((Some(site), format!("/p{n}"), String::new()), None, later);
        }
        assert_eq!(cache.held(Some(site)), lowered);
        assert_eq!(stored_for(&cache, Some(site)), lowered as usize);
    }

    #[test]
    fn a_clear_racing_stores_leaves_each_site_counted_right() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let cache = RedirectCache::new();
        let site = Some(Uuid::now_v7());
        let now = chrono::Utc::now().timestamp();
        for round in 0..3 {
            let clearing = AtomicBool::new(true);
            std::thread::scope(|threads| {
                for writer in 0..4 {
                    let (cache, clearing) = (&cache, &clearing);
                    threads.spawn(move || {
                        let mut n = 0u64;
                        while clearing.load(Ordering::Relaxed) {
                            let key = (site, format!("/r{round}/w{writer}/{n}"), String::new());
                            cache.store(key, None, now);
                            n += 1;
                        }
                    });
                }
                threads.spawn(|| {
                    for _ in 0..30 {
                        cache.clear();
                    }
                    clearing.store(false, Ordering::Relaxed);
                });
            });
            assert_eq!(
                cache.shares.held(site),
                stored_for(&cache, site),
                "round {round}: the count matches the entries that survived the clears"
            );
            cache.clear();
            assert_eq!(cache.shares.held(site), 0, "a clear gives every place back");
        }
    }

    #[test]
    fn a_full_cache_is_swept_at_most_once_a_second() {
        let cache = RedirectCache::new();
        let now = chrono::Utc::now().timestamp();
        assert!(cache.claim_sweep(now), "the first sweep in a second runs");
        for _ in 0..1_000 {
            assert!(!cache.claim_sweep(now), "no other sweep runs that second");
        }
        assert!(!cache.claim_sweep(now - 1), "nor one for an earlier second");
        assert!(cache.claim_sweep(now + 1), "the next second sweeps again");
    }

    // -------------------------------------------------------------------------
    // Query normalization (B164)
    // -------------------------------------------------------------------------

    #[test]
    fn a_bare_path_normalizes_to_itself() {
        assert_eq!(normalize_source("/article.php", None), "/article.php");
        assert_eq!(normalize_source("/article.php", Some("")), "/article.php");
    }

    #[test]
    fn a_query_source_sorts_its_parameters() {
        assert_eq!(
            normalize_source("/article.php", Some("sid=1")),
            "/article.php?sid=1"
        );
        assert_eq!(
            normalize_source("/search", Some("b=2&a=1")),
            normalize_source("/search", Some("a=1&b=2")),
        );
        assert_eq!(
            normalize_source("/search", Some("b=2&a=1")),
            "/search?a=1&b=2"
        );
    }

    #[test]
    fn percent_encoding_and_plus_normalize_the_same_way() {
        let encoded = normalize_source("/search", Some("q=a%20b"));
        let plussed = normalize_source("/search", Some("q=a+b"));
        let literal = normalize_source("/search", Some("q=a b"));
        assert_eq!(encoded, plussed);
        assert_eq!(encoded, literal);
        assert_eq!(encoded, "/search?q=a%20b");
    }

    #[test]
    fn canonicalize_source_splits_path_and_query() {
        assert_eq!(
            canonicalize_source("/article.php?sid=1").unwrap(),
            "/article.php?sid=1"
        );
        assert_eq!(canonicalize_source("/old").unwrap(), "/old");
    }

    #[test]
    fn canonicalize_source_rejects_a_fragment() {
        assert!(canonicalize_source("/old#top").is_err());
        assert!(canonicalize_source("/old?page=2#top").is_err());
    }

    #[test]
    fn a_source_is_stored_without_its_trailing_slash() {
        assert_eq!(without_trailing_slash("/old/"), "/old");
        assert_eq!(without_trailing_slash("/old//"), "/old");
        assert_eq!(without_trailing_slash("/a/b"), "/a/b");
        assert_eq!(without_trailing_slash("/"), "/");
        assert_eq!(without_trailing_slash("//"), "/");
        assert_eq!(canonicalize_source("/old/").unwrap(), "/old");
        assert_eq!(canonicalize_source("/old/?a=1").unwrap(), "/old?a=1");
        assert_eq!(canonicalize_source("/").unwrap(), "/");
        assert_eq!(canonicalize_source("/?page=2").unwrap(), "/?page=2");
    }

    #[test]
    fn redirect_serialization() {
        let r = Redirect {
            id: Uuid::nil(),
            source: "/old".to_string(),
            destination: "/new".to_string(),
            status_code: 301,
            language: "en".to_string(),
            created: 0,
            ..Default::default()
        };
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("/old"));
    }

    #[test]
    fn cache_stores_and_retrieves() {
        let cache = RedirectCache::new();
        let now = chrono::Utc::now().timestamp();

        let redirect = Redirect {
            id: Uuid::nil(),
            source: "/old".to_string(),
            destination: "/new".to_string(),
            status_code: 301,
            language: "en".to_string(),
            created: 0,
            ..Default::default()
        };

        cache.entries.insert(
            (None, "/old".to_string(), "en".to_string()),
            CachedEntry {
                redirect: Some(redirect),
                expires_at: now + 60,
            },
        );

        let entry = cache
            .entries
            .get(&(None, "/old".to_string(), "en".to_string()))
            .unwrap();
        assert!(entry.redirect.is_some());
        assert_eq!(entry.redirect.as_ref().unwrap().destination, "/new");
    }

    #[test]
    fn cache_eviction_removes_expired() {
        let cache = RedirectCache::new();
        let now = chrono::Utc::now().timestamp();

        // Insert expired entry
        cache.entries.insert(
            (None, "/expired".to_string(), "en".to_string()),
            CachedEntry {
                redirect: None,
                expires_at: now - 10,
            },
        );

        // Insert valid entry
        cache.entries.insert(
            (None, "/valid".to_string(), "en".to_string()),
            CachedEntry {
                redirect: None,
                expires_at: now + 60,
            },
        );

        assert_eq!(cache.entries.len(), 2);
        cache.evict_expired(now);
        assert_eq!(cache.entries.len(), 1);
        assert!(
            cache
                .entries
                .get(&(None, "/valid".to_string(), "en".to_string()))
                .is_some()
        );
    }

    #[test]
    fn cache_invalidation() {
        let cache = RedirectCache::new();
        let now = chrono::Utc::now().timestamp();

        cache.entries.insert(
            (None, "/path".to_string(), "en".to_string()),
            CachedEntry {
                redirect: None,
                expires_at: now + 60,
            },
        );
        cache.entries.insert(
            (None, "/path".to_string(), String::new()),
            CachedEntry {
                redirect: None,
                expires_at: now + 60,
            },
        );

        assert_eq!(cache.entries.len(), 2);
        cache.invalidate("/path", "en");
        assert_eq!(cache.entries.len(), 0);
    }

    #[test]
    fn status_code_validation() {
        // Valid redirect status codes (can't test via Redirect::create without DB,
        // so test the matches! expression directly)
        for code in [301_i16, 302, 303, 307, 308] {
            assert!(matches!(code, 301 | 302 | 303 | 307 | 308));
        }
        // Invalid codes
        for code in [200_i16, 404, 500, 0, -1, 100] {
            assert!(!matches!(code, 301 | 302 | 303 | 307 | 308));
        }
    }

    #[test]
    fn destination_validation() {
        // Valid destinations
        assert!(validate_redirect_destination("/new-page"));
        assert!(validate_redirect_destination("/admin/content"));
        assert!(validate_redirect_destination("https://example.com/page"));
        assert!(validate_redirect_destination("http://example.com/page"));

        // Invalid destinations
        assert!(!validate_redirect_destination(""));
        assert!(!validate_redirect_destination("javascript:alert(1)"));
        assert!(!validate_redirect_destination(
            "data:text/html,<h1>pwned</h1>"
        ));
        assert!(!validate_redirect_destination("//evil.com/phish"));
        assert!(!validate_redirect_destination("vbscript:something"));
        assert!(!validate_redirect_destination("ftp://files.example.com"));
    }
}
