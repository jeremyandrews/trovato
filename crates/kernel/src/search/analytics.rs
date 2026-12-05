//! Search analytics: what visitors search for, counted per UTC day.
//!
//! Recording never touches the database on the request path. [`SearchAnalytics`]
//! keeps the counts in memory behind a short synchronous lock; a background task
//! (spawned in `main.rs`) calls [`SearchAnalytics::flush`] every
//! [`FLUSH_INTERVAL`] and once more at shutdown, writing one statement per table
//! that adds to whatever is there, so several kernel processes sum correctly.
//!
//! What is stored, and only this: the UTC day; the query after
//! [`normalize_for_analytics`] (lowercased, whitespace collapsed, email
//! addresses and numbers of six or more digits replaced, at most 100
//! characters); how many searches it had and how many found nothing; and per
//! day the expansion cache hits and misses and the follow-up sentiment counts
//! ([`super::sentiment`]). Never an IP address, account, session, user agent,
//! referrer or a time finer than the day, in a table or in a log line.
//!
//! Every count belongs to a blog (hosted tenancy part 6): the blog of the
//! request that searched, [`crate::tenant_scope::write_tenant`], which is the
//! default tenant on a single site install and outside any request. Rows are
//! keyed `(tenant_id, day, query)` and `(tenant_id, day)`, so one blog's
//! report never counts another's searches.
//!
//! Bounded: at most [`MAX_KEYS_PER_WINDOW`] distinct (blog, day, query) keys wait
//! between flushes; past that, new queries are dropped and the number dropped is
//! logged at the next flush. A flush that fails is logged and its batch
//! dropped, so memory never grows with an unreachable database. A crash loses at
//! most one flush window.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::NaiveDate;
use sqlx::PgPool;
use uuid::Uuid;

use super::{SearchSettings, normalize_query};

/// How often the background task flushes.
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(30);

/// Most distinct (blog, day, query) keys held between two flushes.
pub const MAX_KEYS_PER_WINDOW: usize = 10_000;

/// Longest stored query, in characters.
pub const MAX_QUERY_CHARS: usize = 100;

/// Digits from which a number is treated as an identifier (a phone, account or
/// order number) and not stored.
pub const LONG_NUMBER_DIGITS: usize = 6;

/// The form a query is stored in, or `None` when nothing is left to store.
///
/// [`normalize_query`] first (trim, collapse whitespace, lowercase), then every
/// email shaped token becomes `[email]` and every number shaped token with six
/// or more digits `[number]`, then the result is cut to [`MAX_QUERY_CHARS`]
/// characters.
pub fn normalize_for_analytics(query: &str) -> Option<String> {
    let normalized = normalize_query(query);
    let redacted = normalized
        .split(' ')
        .map(|token| {
            if is_email_shaped(token) {
                "[email]".to_string()
            } else if is_long_number(token) {
                "[number]".to_string()
            } else {
                token.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let stored: String = redacted.chars().take(MAX_QUERY_CHARS).collect();
    let stored = stored.trim_end().to_string();
    (!stored.is_empty()).then_some(stored)
}

/// Whether `token` looks like an email address: something, `@`, then a domain
/// with a dot that has something on both sides.
fn is_email_shaped(token: &str) -> bool {
    let Some((local, domain)) = token.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain
            .rsplit_once('.')
            .is_some_and(|(host, tld)| !host.is_empty() && !tld.is_empty())
}

/// Whether `token` is a number written out: only digits and the punctuation
/// numbers are written with (`+ - . , ( ) / #`), at least [`LONG_NUMBER_DIGITS`]
/// digits in all. So `12345678`, `+44(0)20-7946-0958` and `#1234567` are numbers;
/// a word with digits in it (`rtx4090`, a product code, a hex id) is not.
fn is_long_number(token: &str) -> bool {
    token
        .chars()
        .all(|c| c.is_numeric() || "+-.,()/#".contains(c))
        && token.chars().filter(|c| c.is_numeric()).count() >= LONG_NUMBER_DIGITS
}

/// A per day counter other than the query counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Counter {
    /// An expansion served from the cache.
    ExpansionHit,
    /// An expansion that had to go to the provider.
    ExpansionMiss,
    /// A follow-up classified as satisfied.
    Satisfied,
    /// A follow-up classified as confused.
    Confused,
    /// A follow-up classified as unmet.
    Unmet,
}

/// One day's counters, in [`Counter`] order.
type DayCounters = [i32; 5];

#[derive(Default)]
struct Pending {
    queries: HashMap<(Uuid, NaiveDate, String), (i32, i32)>,
    days: HashMap<(Uuid, NaiveDate), DayCounters>,
    dropped: u64,
    dropped_sentiment: u64,
}

/// The in process aggregator. One per kernel process, owned by the search
/// service.
pub struct SearchAnalytics {
    pool: PgPool,
    pending: Mutex<Pending>,
    /// Held for the whole of a flush, so two flushes never interleave.
    flush_lock: tokio::sync::Mutex<()>,
}

impl SearchAnalytics {
    /// A new, empty aggregator writing to `pool`.
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            pending: Mutex::new(Pending::default()),
            flush_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Count one search for `query` that found `result_count` results, on the
    /// current request's blog.
    ///
    /// Synchronous and non blocking: a short lock on the in memory map and
    /// nothing else. Does nothing when analytics is off or the query normalizes
    /// to nothing.
    pub fn record(&self, settings: &SearchSettings, query: &str, result_count: u64) {
        if !settings.analytics_enabled {
            return;
        }
        let Some(query) = normalize_for_analytics(query) else {
            return;
        };
        let key = (crate::tenant_scope::write_tenant(), today(), query);
        let mut pending = self.lock_pending();
        let full = pending.queries.len() >= MAX_KEYS_PER_WINDOW;
        match pending.queries.get_mut(&key) {
            Some(entry) => add(entry, result_count),
            None if full => pending.dropped += 1,
            None => {
                let mut entry = (0, 0);
                add(&mut entry, result_count);
                pending.queries.insert(key, entry);
            }
        }
    }

    /// Add one to a per day counter of the current request's blog. Synchronous and non blocking, like
    /// [`record`](Self::record), and likewise a no-op with analytics off.
    pub fn count(&self, settings: &SearchSettings, counter: Counter) {
        if !settings.analytics_enabled {
            return;
        }
        let mut pending = self.lock_pending();
        let day = pending
            .days
            .entry((crate::tenant_scope::write_tenant(), today()))
            .or_default();
        let slot = &mut day[counter as usize];
        *slot = slot.saturating_add(1);
    }

    /// Note one follow-up the sentiment queue had no room for; the count is
    /// logged at the next flush.
    pub fn note_dropped_sentiment(&self) {
        self.lock_pending().dropped_sentiment += 1;
    }

    /// Write everything pending, one statement per table, adding to the rows
    /// already there. A batch that fails to write is logged and dropped.
    pub async fn flush(&self) -> Result<()> {
        let _flushing = self.flush_lock.lock().await;
        let batch = std::mem::take(&mut *self.lock_pending());

        if batch.dropped_sentiment > 0 {
            tracing::warn!(
                dropped = batch.dropped_sentiment,
                "sentiment classifier queue was full; follow-ups went unclassified"
            );
        }
        if batch.dropped > 0 {
            tracing::warn!(
                dropped = batch.dropped,
                limit = MAX_KEYS_PER_WINDOW,
                "search analytics dropped new queries past the per window limit"
            );
        }

        let result = write_batch(&self.pool, batch).await;
        if let Err(ref e) = result {
            tracing::warn!(error = %e, "search analytics flush failed; batch dropped");
        }
        result
    }

    /// Wait for the flush lock and hold it.
    ///
    /// For a caller that must keep the writer still: a test proving that
    /// recording does not wait on it.
    #[doc(hidden)]
    pub async fn lock_flush(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.flush_lock.lock().await
    }

    /// Delete rows older than `retention_days` from both tables, one `DELETE`
    /// each. Returns the number of rows deleted.
    pub async fn prune(&self, retention_days: u32) -> Result<u64> {
        let cutoff = today() - chrono::Duration::days(i64::from(retention_days));
        let queries = sqlx::query("DELETE FROM search_query_daily WHERE day < $1")
            .bind(cutoff)
            .execute(&self.pool)
            .await
            .context("prune search_query_daily")?
            .rows_affected();
        let days = sqlx::query("DELETE FROM search_daily WHERE day < $1")
            .bind(cutoff)
            .execute(&self.pool)
            .await
            .context("prune search_daily")?
            .rows_affected();
        Ok(queries + days)
    }

    fn lock_pending(&self) -> std::sync::MutexGuard<'_, Pending> {
        // A panic while holding this lock leaves plain counters behind, which
        // are still safe to use.
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn add(entry: &mut (i32, i32), result_count: u64) {
    entry.0 = entry.0.saturating_add(1);
    if result_count == 0 {
        entry.1 = entry.1.saturating_add(1);
    }
}

/// Today in UTC: the finest time analytics keeps.
fn today() -> NaiveDate {
    chrono::Utc::now().date_naive()
}

/// Write `batch`, adding to the rows already there. The counts of a blog
/// deleted since they were recorded are left out rather than failing the
/// whole batch on the foreign key, which would drop every other blog's. The
/// batch's blogs are locked against deletion (`FOR KEY SHARE`) in the same
/// statement, so a blog deleted while the flush runs is either seen as gone
/// or waits for the flush; it never fails it.
async fn write_batch(pool: &PgPool, batch: Pending) -> Result<()> {
    if !batch.queries.is_empty() {
        let mut tenants = Vec::with_capacity(batch.queries.len());
        let mut days = Vec::with_capacity(batch.queries.len());
        let mut queries = Vec::with_capacity(batch.queries.len());
        let mut searches = Vec::with_capacity(batch.queries.len());
        let mut zero = Vec::with_capacity(batch.queries.len());
        for ((tenant, day, query), (s, z)) in batch.queries {
            tenants.push(tenant);
            days.push(day);
            queries.push(query);
            searches.push(s);
            zero.push(z);
        }
        sqlx::query(
            r#"
            WITH live AS (
                SELECT id FROM tenant WHERE id = ANY($5::uuid[]) FOR KEY SHARE
            )
            INSERT INTO search_query_daily (tenant_id, day, query, searches, zero_results)
            SELECT * FROM unnest($5::uuid[], $1::date[], $2::text[], $3::int[], $4::int[])
                AS u(tenant_id, day, query, searches, zero_results)
            WHERE u.tenant_id IN (SELECT id FROM live)
            ON CONFLICT (tenant_id, day, query) DO UPDATE SET
                searches = search_query_daily.searches + EXCLUDED.searches,
                zero_results = search_query_daily.zero_results + EXCLUDED.zero_results
            "#,
        )
        .bind(&days)
        .bind(&queries)
        .bind(&searches)
        .bind(&zero)
        .bind(&tenants)
        .execute(pool)
        .await
        .context("flush search_query_daily")?;
    }

    if !batch.days.is_empty() {
        let mut tenants = Vec::with_capacity(batch.days.len());
        let mut days = Vec::with_capacity(batch.days.len());
        let mut columns: [Vec<i32>; 5] = Default::default();
        for ((tenant, day), counters) in batch.days {
            tenants.push(tenant);
            days.push(day);
            for (column, value) in columns.iter_mut().zip(counters) {
                column.push(value);
            }
        }
        let [hits, misses, satisfied, confused, unmet] = columns;
        sqlx::query(
            r#"
            WITH live AS (
                SELECT id FROM tenant WHERE id = ANY($7::uuid[]) FOR KEY SHARE
            )
            INSERT INTO search_daily
                (tenant_id, day, expansion_hits, expansion_misses, satisfied, confused, unmet)
            SELECT * FROM unnest(
                $7::uuid[], $1::date[], $2::int[], $3::int[], $4::int[], $5::int[], $6::int[]
            ) AS u(tenant_id, day, expansion_hits, expansion_misses, satisfied, confused, unmet)
            WHERE u.tenant_id IN (SELECT id FROM live)
            ON CONFLICT (tenant_id, day) DO UPDATE SET
                expansion_hits = search_daily.expansion_hits + EXCLUDED.expansion_hits,
                expansion_misses = search_daily.expansion_misses + EXCLUDED.expansion_misses,
                satisfied = search_daily.satisfied + EXCLUDED.satisfied,
                confused = search_daily.confused + EXCLUDED.confused,
                unmet = search_daily.unmet + EXCLUDED.unmet
            "#,
        )
        .bind(&days)
        .bind(&hits)
        .bind(&misses)
        .bind(&satisfied)
        .bind(&confused)
        .bind(&unmet)
        .bind(&tenants)
        .execute(pool)
        .await
        .context("flush search_daily")?;
    }

    Ok(())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn aggregator() -> SearchAnalytics {
        SearchAnalytics::new(
            PgPool::connect_lazy("postgres://localhost/unused").expect("a lazy pool"),
        )
    }

    #[test]
    fn emails_and_long_numbers_are_replaced() {
        assert_eq!(
            normalize_for_analytics("Mail a.b@c.io or (x@y.org) 1234567890 x12345678y 12345"),
            Some("mail [email] or [email] [number] x12345678y 12345".to_string())
        );
        assert_eq!(
            normalize_for_analytics("+44(0)20-7946-0958 #1234567 12-34 12.5"),
            Some("[number] [number] 12-34 12.5".to_string())
        );
        assert_eq!(
            normalize_for_analytics("@handle and a@b"),
            Some("@handle and a@b".to_string())
        );
    }

    #[test]
    fn the_stored_query_is_at_most_100_characters() {
        let stored = normalize_for_analytics(&"ab ".repeat(80)).unwrap();
        assert!(stored.chars().count() <= MAX_QUERY_CHARS);
        assert!(!stored.ends_with(' '));
    }

    #[tokio::test]
    async fn the_window_is_bounded_and_counts_what_it_drops() {
        let a = aggregator();
        let on = SearchSettings::default();
        for i in 0..MAX_KEYS_PER_WINDOW {
            a.record(&on, &format!("q{i}"), 1);
        }
        // A known key still counts; a new one is dropped.
        a.record(&on, "q0", 0);
        a.record(&on, "brand new", 1);
        let pending = a.lock_pending();
        assert_eq!(pending.queries.len(), MAX_KEYS_PER_WINDOW);
        assert_eq!(pending.dropped, 1);
        let default = crate::models::tenant::DEFAULT_TENANT_ID;
        assert_eq!(
            pending.queries[&(default, today(), "q0".to_string())],
            (2, 1)
        );
    }

    /// A search on a blog is counted on that blog (hosted tenancy part 6):
    /// the same query on two blogs is two keys, never one.
    #[tokio::test]
    async fn each_blog_counts_its_own_searches() {
        let a = aggregator();
        let on = SearchSettings::default();
        let blog = Uuid::now_v7();
        let scope = crate::tenant_scope::Scope {
            tenant: blog,
            network_host: false,
        };
        crate::tenant_scope::scope(scope, async {
            a.record(&on, "shared", 0);
            a.count(&on, Counter::Unmet);
        })
        .await;
        a.record(&on, "shared", 3);
        let default = crate::models::tenant::DEFAULT_TENANT_ID;
        let pending = a.lock_pending();
        assert_eq!(
            pending.queries[&(blog, today(), "shared".to_string())],
            (1, 1)
        );
        assert_eq!(
            pending.queries[&(default, today(), "shared".to_string())],
            (1, 0)
        );
        assert_eq!(pending.days[&(blog, today())], [0, 0, 0, 0, 1]);
        assert!(!pending.days.contains_key(&(default, today())));
    }

    #[tokio::test]
    async fn counters_add_up_per_day() {
        let a = aggregator();
        let on = SearchSettings::default();
        a.count(&on, Counter::ExpansionHit);
        a.count(&on, Counter::ExpansionHit);
        a.count(&on, Counter::Unmet);
        let off = SearchSettings {
            analytics_enabled: false,
            ..SearchSettings::default()
        };
        a.count(&off, Counter::Unmet);
        let default = crate::models::tenant::DEFAULT_TENANT_ID;
        assert_eq!(a.lock_pending().days[&(default, today())], [2, 0, 0, 0, 1]);
    }
}
