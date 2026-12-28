//! The 404 log: every address a visitor requested that the site could not
//! find, aggregated per `(path, language)` in `not_found_log` (B306), for
//! `/admin/reports/page-not-found`.
//!
//! [`record_not_found`] is a middleware layer placed directly outside
//! [`crate::middleware::check_redirect`], inside
//! [`crate::middleware::negotiate_language`]: it sees exactly the path and
//! language a redirect would have matched. It never waits on the database: a
//! hit is handed to a bounded channel with `try_send` and dropped if the
//! channel is full, the same shape as [`crate::system_log`]'s writer. A
//! background task drains the channel in batches, coalesces each batch by
//! `(path, language)` in memory, and writes it in one statement.
//!
//! No IP address, user id, user agent or query string is ever stored.

use std::collections::BTreeMap;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use sqlx::PgPool;
use tokio::sync::mpsc;

use crate::cache::reload::ReloadOrder;
use crate::middleware::language::ResolvedLanguage;
use crate::middleware::redirect::skips_redirects;
use crate::state::AppState;

/// Rows waiting for the writer before the layer starts dropping them.
const CHANNEL_CAPACITY: usize = 2048;

/// Rows the writer drains in one batch.
const BATCH: usize = 200;

/// The longest path or referrer kept, in characters.
pub const MAX_LENGTH: usize = 2048;

/// The `site_config` key the settings are stored under.
pub const SETTINGS_KEY: &str = "not_found_log";

/// Default retention window, in days.
pub const DEFAULT_RETENTION_DAYS: i64 = 90;

/// The longest retention the settings accept, in days (a thousand years): far
/// past any real window, and small enough that the cutoff arithmetic cannot
/// overflow.
pub const MAX_RETENTION_DAYS: i64 = 365_000;

/// Default row cap.
pub const DEFAULT_MAX_ROWS: i64 = 10_000;

/// Case-insensitive substrings an address is never recorded under, one per
/// line in the settings form.
pub const DEFAULT_IGNORE: &[&str] = &[
    "wp-admin",
    "wp-login",
    "wp-content",
    "wp-includes",
    "xmlrpc",
    ".php",
    ".asp",
    ".env",
    ".git",
    "cgi-bin",
];

fn truncate(mut s: String, max: usize) -> String {
    if let Some((at, _)) = s.char_indices().nth(max) {
        s.truncate(at);
    }
    s
}

/// A single 404, as the layer records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotFoundHit {
    /// The site the request was for (the default tenant on a single site).
    pub tenant: uuid::Uuid,
    pub path: String,
    pub language: String,
    pub referrer: Option<String>,
    pub when: i64,
}

/// One row the writer upserts, after coalescing a batch by `(path, language)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalescedHit {
    pub tenant: uuid::Uuid,
    pub path: String,
    pub language: String,
    pub referrer: Option<String>,
    pub hits: i64,
    pub first_seen: i64,
    pub last_seen: i64,
}

/// The settings the report's settings form edits, held in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotFoundLogSettings {
    pub enabled: bool,
    pub retention_days: i64,
    pub max_rows: i64,
    /// Case-insensitive substrings; a matching path is never recorded.
    pub ignore: Vec<String>,
}

impl Default for NotFoundLogSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            retention_days: DEFAULT_RETENTION_DAYS,
            max_rows: DEFAULT_MAX_ROWS,
            ignore: DEFAULT_IGNORE.iter().map(|s| (*s).to_string()).collect(),
        }
    }
}

impl NotFoundLogSettings {
    /// Read the settings out of the `site_config` value they are stored
    /// under. Anything missing or the wrong shape falls back to the default.
    pub fn from_value(value: Option<&serde_json::Value>) -> Self {
        let defaults = Self::default();
        let Some(value) = value else {
            return defaults;
        };
        let enabled = value
            .get("enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(defaults.enabled);
        let retention_days = value
            .get("retention_days")
            .and_then(serde_json::Value::as_i64)
            .filter(|n| (1..=MAX_RETENTION_DAYS).contains(n))
            .unwrap_or(defaults.retention_days);
        let max_rows = value
            .get("max_rows")
            .and_then(serde_json::Value::as_i64)
            .filter(|n| *n > 0)
            .unwrap_or(defaults.max_rows);
        let ignore = value
            .get("ignore")
            .and_then(serde_json::Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(|v| v.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or(defaults.ignore);
        Self {
            enabled,
            retention_days,
            max_rows,
            ignore,
        }
    }

    /// The settings as one `site_config` JSON value.
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.enabled,
            "retention_days": self.retention_days,
            "max_rows": self.max_rows,
            "ignore": self.ignore,
        })
    }

    /// Load the settings from the database, or the default if unset.
    pub async fn load(pool: &PgPool) -> Self {
        match crate::models::SiteConfig::get(pool, SETTINGS_KEY).await {
            Ok(value) => Self::from_value(value.as_ref()),
            Err(e) => {
                tracing::warn!(error = %e, "failed to read the 404 log settings, using the default");
                Self::default()
            }
        }
    }
}

/// Whether `path` matches one of `ignore`'s case-insensitive substrings.
pub fn is_ignored(path: &str, ignore: &[String]) -> bool {
    // No allocation: this runs on every candidate 404.
    let path = path.as_bytes();
    ignore.iter().any(|pattern| {
        let pattern = pattern.as_bytes();
        !pattern.is_empty()
            && path
                .windows(pattern.len())
                .any(|window| window.eq_ignore_ascii_case(pattern))
    })
}

/// `referrer` with its query string and fragment cut, truncated to
/// [`MAX_LENGTH`] characters. `None` for an unparsable or empty value.
pub fn clean_referrer(referrer: &str) -> Option<String> {
    let trimmed = referrer.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    if without_query.is_empty() {
        return None;
    }
    Some(truncate(without_query.to_string(), MAX_LENGTH))
}

/// Coalesce a batch of hits by `(path, language)`: one row per key, with
/// `hits` the count, `first_seen`/`last_seen` the earliest/latest `when`, and
/// `referrer` the one on the hit with the latest `when` (a tie goes to the
/// later hit in channel order, as the upsert's `>=` does across batches).
pub fn coalesce(hits: &[NotFoundHit]) -> Vec<CoalescedHit> {
    let mut rows: BTreeMap<(uuid::Uuid, String, String), CoalescedHit> = BTreeMap::new();
    for hit in hits {
        let key = (hit.tenant, hit.path.clone(), hit.language.clone());
        rows.entry(key)
            .and_modify(|row| {
                row.hits += 1;
                row.first_seen = row.first_seen.min(hit.when);
                if hit.when >= row.last_seen {
                    row.last_seen = hit.when;
                    row.referrer = hit.referrer.clone();
                }
            })
            .or_insert_with(|| CoalescedHit {
                tenant: hit.tenant,
                path: hit.path.clone(),
                language: hit.language.clone(),
                referrer: hit.referrer.clone(),
                hits: 1,
                first_seen: hit.when,
                last_seen: hit.when,
            });
    }
    rows.into_values().collect()
}

/// Write `rows` in one statement: an insert for a path and language not seen
/// before, an update (hits added, `last_seen` and `referrer` from the newest
/// hit, `first_seen` kept) for one already there.
pub async fn insert_batch(pool: &PgPool, rows: &[CoalescedHit]) -> Result<(), sqlx::Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tenants = Vec::with_capacity(rows.len());
    let mut paths = Vec::with_capacity(rows.len());
    let mut languages = Vec::with_capacity(rows.len());
    let mut referrers = Vec::with_capacity(rows.len());
    let mut hits = Vec::with_capacity(rows.len());
    let mut first_seens = Vec::with_capacity(rows.len());
    let mut last_seens = Vec::with_capacity(rows.len());
    for row in rows {
        tenants.push(row.tenant);
        paths.push(row.path.clone());
        languages.push(row.language.clone());
        referrers.push(row.referrer.clone());
        hits.push(row.hits);
        first_seens.push(row.first_seen);
        last_seens.push(row.last_seen);
    }
    sqlx::query(
        "INSERT INTO not_found_log (tenant_id, path, language, referrer, hits, first_seen, last_seen) \
         SELECT * FROM UNNEST($1::uuid[], $2::varchar[], $3::varchar[], $4::varchar[], \
         $5::bigint[], $6::bigint[], $7::bigint[]) \
         ON CONFLICT (tenant_id, path, language) DO UPDATE SET \
            hits = not_found_log.hits + EXCLUDED.hits, \
            last_seen = GREATEST(not_found_log.last_seen, EXCLUDED.last_seen), \
            referrer = CASE WHEN EXCLUDED.last_seen >= not_found_log.last_seen \
                            THEN EXCLUDED.referrer ELSE not_found_log.referrer END, \
            first_seen = LEAST(not_found_log.first_seen, EXCLUDED.first_seen)",
    )
    .bind(&tenants)
    .bind(&paths)
    .bind(&languages)
    .bind(&referrers)
    .bind(&hits)
    .bind(&first_seens)
    .bind(&last_seens)
    .execute(pool)
    .await?;
    Ok(())
}

/// Delete rows older than `days` (by `last_seen`), then all but the `max_rows`
/// highest by hits. Returns how many rows went.
pub async fn prune(pool: &PgPool, days: i64, max_rows: i64) -> Result<u64, sqlx::Error> {
    let cutoff = chrono::Utc::now()
        .timestamp()
        .saturating_sub(days.clamp(0, MAX_RETENTION_DAYS) * 86_400);
    let by_age = sqlx::query("DELETE FROM not_found_log WHERE last_seen < $1")
        .bind(cutoff)
        .execute(pool)
        .await?
        .rows_affected();
    let by_count = sqlx::query(
        "DELETE FROM not_found_log WHERE ctid NOT IN \
         (SELECT ctid FROM not_found_log ORDER BY hits DESC LIMIT $1)",
    )
    .bind(max_rows.max(0))
    .execute(pool)
    .await?
    .rows_affected();
    Ok(by_age + by_count)
}

/// Delete rows the 404 log no longer needs to show: a path that now resolves
/// as a Live URL alias in its language, an existing content item's
/// `/item/<uuid>` (an item of another kind has no page there), or
/// (only when `redirects_enabled`) a redirect source in its language.
pub async fn clear_resolved(pool: &PgPool, redirects_enabled: bool) -> Result<u64, sqlx::Error> {
    clear_resolved_where(pool, redirects_enabled, None).await
}

/// [`clear_resolved`] among the rows for `paths` only, every language and
/// site: the same rule, without touching any other entry.
///
/// For a caller that owns some entries and must not sweep the rest, as a test
/// sharing the database with others does: a whole log sweep removed the
/// entries another test had just written and was about to count.
pub async fn clear_resolved_among(
    pool: &PgPool,
    redirects_enabled: bool,
    paths: &[String],
) -> Result<u64, sqlx::Error> {
    clear_resolved_where(pool, redirects_enabled, Some(paths)).await
}

/// [`clear_resolved`], limited to `paths` when given.
async fn clear_resolved_where(
    pool: &PgPool,
    redirects_enabled: bool,
    paths: Option<&[String]>,
) -> Result<u64, sqlx::Error> {
    let mut removed = sqlx::query(
        "DELETE FROM not_found_log n WHERE ($2::text[] IS NULL OR n.path = ANY($2)) \
            AND EXISTS ( \
            SELECT 1 FROM url_alias a \
            WHERE a.stage_id = $1 AND a.alias = n.path AND a.language = n.language \
              AND a.tenant_id = n.tenant_id)",
    )
    .bind(crate::models::stage::LIVE_STAGE_ID)
    .bind(paths)
    .execute(pool)
    .await?
    .rows_affected();

    removed += sqlx::query(
        "DELETE FROM not_found_log n WHERE ($1::text[] IS NULL OR n.path = ANY($1)) \
            AND n.path ~* '^/item/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' \
            AND EXISTS ( \
            SELECT 1 FROM item i WHERE i.tenant_id = n.tenant_id AND i.kind = 0 AND i.id = \
                CASE WHEN n.path ~* '^/item/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' \
                     THEN substring(n.path from 7)::uuid END)",
    )
    .bind(paths)
    .execute(pool)
    .await?
    .rows_affected();

    if redirects_enabled {
        removed += sqlx::query(
            "DELETE FROM not_found_log n WHERE ($1::text[] IS NULL OR n.path = ANY($1)) \
                AND EXISTS ( \
                SELECT 1 FROM redirect r WHERE r.source = n.path AND r.tenant_id = n.tenant_id \
                  AND (r.language = n.language OR r.language = ''))",
        )
        .bind(paths)
        .execute(pool)
        .await?
        .rows_affected();
    }

    Ok(removed)
}

/// One row as the report shows it.
#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct NotFoundLogEntry {
    pub path: String,
    pub language: String,
    pub referrer: Option<String>,
    pub hits: i64,
    pub first_seen: i64,
    pub last_seen: i64,
}

/// The statement for one report ordering: a fixed text per allowed column and
/// direction, so no caller can pass SQL through. Anything else sorts by hits,
/// most first.
fn list_statement(order_by: Option<&str>) -> &'static str {
    macro_rules! statement {
        ($order:literal) => {
            concat!(
                "SELECT path, language, referrer, hits, first_seen, last_seen FROM not_found_log \
                 WHERE true{tenant} ORDER BY ",
                $order,
                ", last_seen DESC LIMIT $1 OFFSET $2"
            )
        };
    }
    match order_by {
        Some("hits ASC") => statement!("hits ASC"),
        Some("first_seen ASC") => statement!("first_seen ASC"),
        Some("first_seen DESC") => statement!("first_seen DESC"),
        Some("last_seen ASC") => statement!("last_seen ASC"),
        Some("last_seen DESC") => statement!("last_seen DESC"),
        _ => statement!("hits DESC"),
    }
}

/// One page of the current site's entries and its total row count, sorted by
/// hits descending unless `order_by` names one of the report's orderings
/// (`hits`, `first_seen` or `last_seen`, then `ASC` or `DESC`).
pub async fn list(
    pool: &PgPool,
    order_by: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<NotFoundLogEntry>, i64), sqlx::Error> {
    let tenant = crate::tenant_scope::sql_filter("tenant_id");
    // SAFETY of the assertion: the template is one of the fixed statements
    // above and `tenant` is a hyphenated UUID or empty.
    let list_sql = list_statement(order_by).replace("{tenant}", &tenant);
    let entries = sqlx::query_as::<_, NotFoundLogEntry>(sqlx::AssertSqlSafe(list_sql))
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;
    let count_sql = format!("SELECT count(*) FROM not_found_log WHERE true{tenant}");
    let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count_sql))
        .fetch_one(pool)
        .await?;
    Ok((entries, total))
}

/// Delete the current site's entry for one source and language (every
/// language when `language` is empty, a redirect for all languages): called after a redirect is
/// created or updated for it, so the report does not keep showing an address
/// that already has a redirect.
pub async fn delete_one(pool: &PgPool, path: &str, language: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM not_found_log WHERE tenant_id = $1 AND path = $2 \
         AND ($3::text = '' OR language = $3)",
    )
    .bind(crate::tenant_scope::write_tenant())
    .bind(path)
    .bind(language)
    .execute(pool)
    .await?;
    Ok(())
}

/// The channel, its receiver, and the settings this process holds in memory.
///
/// Loaded once, like [`crate::middleware::language::LanguageSet`]: the
/// request path only ever reads `settings()` (a lock and a clone of an
/// `Arc`), never the database, so a flood of 404s never costs a query.
pub struct NotFoundLogState {
    sender: mpsc::Sender<NotFoundHit>,
    receiver: tokio::sync::Mutex<Option<mpsc::Receiver<NotFoundHit>>>,
    settings: parking_lot::RwLock<std::sync::Arc<NotFoundLogSettings>>,
    /// Orders [`Self::reload_settings`]: a save and a bump often overlap.
    reloads: ReloadOrder,
}

impl NotFoundLogState {
    pub fn new(settings: NotFoundLogSettings) -> Self {
        let (sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);
        Self {
            sender,
            receiver: tokio::sync::Mutex::new(Some(receiver)),
            settings: parking_lot::RwLock::new(std::sync::Arc::new(settings)),
            reloads: ReloadOrder::new(),
        }
    }

    /// The settings this server last loaded.
    pub fn settings(&self) -> std::sync::Arc<NotFoundLogSettings> {
        self.settings.read().clone()
    }

    /// Read the settings again from the database and serve them from the
    /// next request: what a save on the settings form, here or on another
    /// server, does. Of two at once the one begun last wins.
    ///
    /// # Errors
    ///
    /// When the settings cannot be read; those in use are kept.
    pub async fn reload_settings(&self, pool: &PgPool) -> anyhow::Result<()> {
        let read = async {
            let value = crate::models::SiteConfig::get(pool, SETTINGS_KEY).await?;
            Ok(std::sync::Arc::new(NotFoundLogSettings::from_value(
                value.as_ref(),
            )))
        };
        self.reloads
            .run(read, |settings| {
                std::mem::replace(&mut *self.settings.write(), settings)
            })
            .await
    }

    /// Hand a hit to the channel. Never waits: a full channel drops it.
    pub fn record(&self, hit: NotFoundHit) {
        let _ = self.sender.try_send(hit);
    }

    /// Drain the channel into `not_found_log` until the sender side is gone.
    /// Called once, at startup.
    pub async fn spawn_writer(&self, pool: PgPool) {
        let Some(receiver) = self.receiver.lock().await.take() else {
            return;
        };
        tokio::spawn(async move {
            let mut receiver = receiver;
            let mut batch = Vec::with_capacity(BATCH);
            while receiver.recv_many(&mut batch, BATCH).await > 0 {
                let rows = coalesce(&batch);
                if let Err(e) = insert_batch(&pool, &rows).await {
                    tracing::debug!(error = %e, rows = rows.len(), "404 log write failed");
                }
                batch.clear();
            }
        });
    }

    /// Test-only: drain whatever is queued right now, with no wait for a
    /// batch to fill or for a background task to run, and write it.
    /// Returns how many distinct `(path, language)` rows were written.
    pub async fn flush_for_test(&self, pool: &PgPool) -> usize {
        let mut guard = self.receiver.lock().await;
        let Some(receiver) = guard.as_mut() else {
            return 0;
        };
        let mut batch = Vec::new();
        while let Ok(hit) = receiver.try_recv() {
            batch.push(hit);
        }
        let rows = coalesce(&batch);
        let count = rows.len();
        if let Err(e) = insert_batch(pool, &rows).await {
            tracing::debug!(error = %e, "404 log test flush failed");
        }
        count
    }
}

/// The middleware layer. Placed directly outside
/// [`crate::middleware::check_redirect`], inside
/// [`crate::middleware::negotiate_language`].
pub async fn record_not_found(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    // Decide from the method and path alone, before the response exists, so
    // a request that cannot be recorded (the log off, a system or ignored
    // path, a method other than GET or HEAD) copies nothing.
    let settings = state.not_found_log().settings();
    if !is_candidate(request.method(), request.uri().path(), &settings) {
        return next.run(request).await;
    }

    let path = request.uri().path().to_string();
    let language = request
        .extensions()
        .get::<ResolvedLanguage>()
        .map(|l| l.0.clone());
    let referrer = request.headers().get(header::REFERER).cloned();

    let response = next.run(request).await;

    if response.status() == StatusCode::NOT_FOUND {
        let language = language.unwrap_or_else(|| state.default_language());
        state.not_found_log().record(NotFoundHit {
            tenant: crate::tenant_scope::write_tenant(),
            path: truncate(path, MAX_LENGTH),
            language,
            referrer: referrer
                .as_ref()
                .and_then(|v| v.to_str().ok())
                .and_then(clean_referrer),
            when: chrono::Utc::now().timestamp(),
        });
    }

    response
}

/// Whether a response for `method` to `path`, with final `status`, is one the
/// 404 log keeps: a `404` to a `GET` or `HEAD`, the log turned on, the path
/// neither a system path nor on the ignore list.
pub fn should_record(
    status: StatusCode,
    method: &Method,
    path: &str,
    settings: &NotFoundLogSettings,
) -> bool {
    status == StatusCode::NOT_FOUND && is_candidate(method, path, settings)
}

/// Whether a request could be recorded if it ends in a 404: the log on, a
/// `GET` or `HEAD`, the path neither a system path nor on the ignore list.
fn is_candidate(method: &Method, path: &str, settings: &NotFoundLogSettings) -> bool {
    settings.enabled
        && matches!(*method, Method::GET | Method::HEAD)
        && !skips_redirects(path)
        && !is_ignored(path, &settings.ignore)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn hit(path: &str, language: &str, referrer: Option<&str>, when: i64) -> NotFoundHit {
        NotFoundHit {
            tenant: uuid::Uuid::nil(),
            path: path.to_string(),
            language: language.to_string(),
            referrer: referrer.map(str::to_string),
            when,
        }
    }

    #[test]
    fn coalesce_counts_hits_and_keeps_the_newest_referrer() {
        let hits = vec![
            hit("/old", "en", Some("https://a.example/one"), 100),
            hit("/old", "en", Some("https://a.example/two"), 200),
            hit("/old", "en", None, 150),
            hit("/other", "en", None, 50),
        ];
        let rows = coalesce(&hits);
        assert_eq!(rows.len(), 2);
        let old = rows.iter().find(|r| r.path == "/old").unwrap();
        assert_eq!(old.hits, 3);
        assert_eq!(old.first_seen, 100);
        assert_eq!(old.last_seen, 200);
        assert_eq!(old.referrer.as_deref(), Some("https://a.example/two"));
    }

    #[test]
    fn coalesce_keys_on_path_and_language() {
        let hits = vec![hit("/x", "en", None, 1), hit("/x", "fr", None, 2)];
        let rows = coalesce(&hits);
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn referrer_is_cut_to_its_path() {
        assert_eq!(
            clean_referrer("https://example.com/page?x=1&y=2#top"),
            Some("https://example.com/page".to_string())
        );
        assert_eq!(clean_referrer(""), None);
        assert_eq!(clean_referrer("   "), None);
        assert_eq!(
            clean_referrer("https://example.com/page"),
            Some("https://example.com/page".to_string())
        );
    }

    #[test]
    fn long_values_are_truncated() {
        let long = "/".to_string() + &"x".repeat(MAX_LENGTH + 50);
        let cut = truncate(long, MAX_LENGTH);
        assert_eq!(cut.chars().count(), MAX_LENGTH);
    }

    #[test]
    fn the_default_ignore_list_matches_common_scans() {
        let ignore = NotFoundLogSettings::default().ignore;
        for path in [
            "/wp-admin/install.php",
            "/wp-login.php",
            "/xmlrpc.php",
            "/.env",
            "/.git/config",
            "/cgi-bin/test",
        ] {
            assert!(is_ignored(path, &ignore), "{path}");
        }
        assert!(!is_ignored("/about-us", &ignore));
    }

    #[test]
    fn ignore_matching_is_case_insensitive() {
        let ignore = vec!["WP-ADMIN".to_string()];
        assert!(is_ignored("/Wp-Admin/x", &ignore));
    }

    #[test]
    fn settings_default_when_unset() {
        let settings = NotFoundLogSettings::from_value(None);
        assert_eq!(settings, NotFoundLogSettings::default());
    }

    #[test]
    fn settings_round_trip_through_a_value() {
        let settings = NotFoundLogSettings {
            enabled: false,
            retention_days: 30,
            max_rows: 500,
            ignore: vec!["foo".to_string()],
        };
        let round_tripped = NotFoundLogSettings::from_value(Some(&settings.to_value()));
        assert_eq!(settings, round_tripped);
    }

    #[test]
    fn should_record_only_a_404_get_or_head_when_enabled_and_not_skipped() {
        let on = NotFoundLogSettings::default();
        let off = NotFoundLogSettings {
            enabled: false,
            ..NotFoundLogSettings::default()
        };
        assert!(should_record(
            StatusCode::NOT_FOUND,
            &Method::GET,
            "/broken",
            &on
        ));
        assert!(should_record(
            StatusCode::NOT_FOUND,
            &Method::HEAD,
            "/broken",
            &on
        ));
        assert!(
            !should_record(StatusCode::OK, &Method::GET, "/broken", &on),
            "not a 404"
        );
        assert!(
            !should_record(StatusCode::NOT_FOUND, &Method::POST, "/broken", &on),
            "not a GET or HEAD"
        );
        assert!(
            !should_record(StatusCode::NOT_FOUND, &Method::GET, "/broken", &off),
            "the log is turned off"
        );
        assert!(
            !should_record(StatusCode::NOT_FOUND, &Method::GET, "/admin/x", &on),
            "a system path"
        );
        assert!(
            !should_record(StatusCode::NOT_FOUND, &Method::GET, "/x/wp-login.php", &on),
            "on the ignore list"
        );
    }

    #[test]
    fn a_non_positive_retention_or_max_rows_keeps_the_default() {
        let settings = NotFoundLogSettings::from_value(Some(
            &serde_json::json!({ "retention_days": 0, "max_rows": -5 }),
        ));
        assert_eq!(settings.retention_days, DEFAULT_RETENTION_DAYS);
        assert_eq!(settings.max_rows, DEFAULT_MAX_ROWS);
    }
}
