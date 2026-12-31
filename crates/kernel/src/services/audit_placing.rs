//! Finds the site of older rows of `audit_log` and `tool_invocation`
//! (BG57s26): those written before a row named its site, and those the
//! release before goes on writing during a deploy.
//!
//! A row is placed only when its site is certain: the site of the item or comment
//! it is about, or else of the account that acted. When the two differ, neither
//! says, or the account is gone or was taken out of the row by its erasure
//! (whoever it was may have been a network administrator, whose words the row
//! still has), the row stays without a site, and the operator alone reads it.
//!
//! An account says where a row is from only since accounts have a site of their
//! own ([`accounts_divided`]): one account wrote on every site before, and which
//! of them became its own says nothing of an older row. Nor does it say so of a
//! row older than its site (the main site is older than any).
//! The same holds of a profile, which goes to another site with its account.
//!
//! A cron task, in short batches that each commit with the place reached
//! (`audit_placing`), so a run that stops goes on where it left off and no
//! write to either table waits longer than a batch. Once the old rows are
//! read, a run reads the few written since.

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

/// Rows read, and at most updated, per transaction.
pub const BATCH: i64 = 1_000;

/// Batches of each table per cron run, some fifty thousand rows.
pub const BATCHES: usize = 50;

/// Seconds a row is left alone after it was written, so that one still being
/// committed is not passed over.
const SETTLED: i64 = 60;

/// One table's batch: the rows after the place reached, each with the site it
/// is certain to be of.
///
/// `$1`, `$2` the place reached, `$3` the newest time read, `$4` the size, `$5`
/// when the accounts were divided between the sites.
macro_rules! batch {
    ($table:literal, $item:literal, $counts:literal, $erased:literal) => {
        concat!(
            "WITH batch AS MATERIALIZED ( \
               SELECT r.id, r.created, r.tenant_id, r.user_id, ",
            $counts,
            " AS counts, ",
            $erased,
            " AS erased, CASE WHEN ",
            $item,
            " ~ '^[0-9a-fA-F]{8}-([0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}$' THEN (",
            $item,
            ")::uuid END AS item \
               FROM ",
            $table,
            " r \
               WHERE r.created >= $1 AND r.created < $3 AND (r.created, r.id) > ($1, $2) \
               ORDER BY r.created, r.id LIMIT $4 \
             ), judged AS ( \
               SELECT b.id, CASE \
                   WHEN b.erased THEN NULL \
                   WHEN b.user_id <> '00000000-0000-0000-0000-000000000000' \
                        AND u.id IS NULL THEN NULL \
                   WHEN u.service_kind IS NULL AND i.tenant_id <> u.tenant_id THEN NULL \
                   ELSE COALESCE(CASE WHEN b.counts AND (i.kind <> 4 OR b.created >= its.created \
                                           OR its.id = '0193a5a0-0001-7000-8000-000000000001') \
                                      THEN i.tenant_id END, \
                                 CASE WHEN u.service_kind IS NULL AND b.created > $5 \
                                           AND (b.created >= home.created OR home.id = \
                                                '0193a5a0-0001-7000-8000-000000000001') \
                                      THEN u.tenant_id END) \
                 END AS site \
               FROM batch b LEFT JOIN item i ON i.id = b.item \
                            LEFT JOIN tenant its ON its.id = i.tenant_id \
                            LEFT JOIN users u ON u.id = b.user_id \
                            LEFT JOIN tenant home ON home.id = u.tenant_id \
               WHERE b.tenant_id IS NULL \
             ), placed AS ( \
               UPDATE ",
            $table,
            " r SET tenant_id = j.site FROM judged j \
               WHERE r.id = j.id AND r.tenant_id IS NULL AND j.site IS NOT NULL \
               RETURNING 1 \
             ) \
             SELECT (SELECT count(*) FROM placed), (SELECT count(*) FROM batch), \
                    l.created, l.id \
             FROM (SELECT 1) one LEFT JOIN LATERAL ( \
               SELECT created, id FROM batch ORDER BY created DESC, id DESC LIMIT 1) l ON true"
        )
    };
}

/// Each table by the name its place is kept under, and its batch. An item a
/// tool call was asked for is what the call was about only when it was done:
/// one refused may name an item of a site it never reached.
const TABLES: [(&str, &str); 2] = [
    (
        "audit_log",
        batch!(
            "audit_log",
            "CASE WHEN r.entity_type IN ('item', 'comment') THEN r.entity_id END",
            "true",
            "(r.details ? 'actor_hash')"
        ),
    ),
    (
        "tool_invocation",
        batch!(
            "tool_invocation",
            "(r.input ->> 'id')",
            "(r.outcome = 'ok')",
            "(r.user_id IS NULL)"
        ),
    ),
];

/// Read on from the place kept under `name`, at most `batches` batches of
/// `size` rows of each table. Returns how many rows were given their site.
///
/// # Errors
///
/// A database failure; the batches before it stay done.
pub async fn place(pool: &PgPool, name: &str, size: i64, batches: usize) -> Result<u64> {
    let divided = accounts_divided(pool).await?;
    place_since(pool, name, size, batches, divided).await
}

/// The kernel migration that gave every account a site of its own (BG56).
const ACCOUNTS_DIVIDED: i64 = 20_261_231_002_300;

/// When the accounts were divided between the sites here. `None` when nothing
/// says so.
///
/// # Errors
///
/// A database failure.
pub async fn accounts_divided(pool: &PgPool) -> Result<Option<i64>> {
    sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM installed_on)::bigint FROM _sqlx_migrations \
         WHERE version = $1 AND success",
    )
    .bind(ACCOUNTS_DIVIDED)
    .fetch_optional(pool)
    .await
    .context("failed to read when the accounts were divided between the sites")
}

/// [`place`], where the accounts were divided between the sites at `divided`
/// ([`accounts_divided`]).
///
/// # Errors
///
/// As [`place`].
pub async fn place_since(
    pool: &PgPool,
    name: &str,
    size: i64,
    batches: usize,
    divided: Option<i64>,
) -> Result<u64> {
    let mut placed = 0;
    for (table, sql) in TABLES {
        // The audit log's plugin may never have been installed, or not have
        // been migrated yet.
        let ready: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid = to_regclass($1) \
             AND attname = 'tenant_id' AND NOT attisdropped)",
        )
        .bind(table)
        .fetch_one(pool)
        .await
        .context("failed to look for the table's site column")?;
        if !ready {
            continue;
        }
        let key = format!("{name}:{table}");
        for _ in 0..batches {
            let (given, read) = place_batch(pool, &key, sql, size, divided).await?;
            placed += given;
            if read < size {
                break;
            }
        }
    }
    Ok(placed)
}

/// One batch and its new place, in one transaction. Returns how many rows
/// were given their site, and how many were read.
async fn place_batch(
    pool: &PgPool,
    key: &str,
    sql: &'static str,
    size: i64,
    divided: Option<i64>,
) -> Result<(u64, i64)> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO audit_placing (name, created, row_id) VALUES ($1, 0, $2) \
         ON CONFLICT (name) DO NOTHING",
    )
    .bind(key)
    .bind(Uuid::nil())
    .execute(&mut *tx)
    .await?;
    let (created, row): (i64, Uuid) =
        sqlx::query_as("SELECT created, row_id FROM audit_placing WHERE name = $1 FOR UPDATE")
            .bind(key)
            .fetch_one(&mut *tx)
            .await?;
    let (placed, read, created, row): (i64, i64, Option<i64>, Option<Uuid>) = sqlx::query_as(sql)
        .bind(created)
        .bind(row)
        .bind(chrono::Utc::now().timestamp() - SETTLED)
        .bind(size)
        .bind(divided)
        .fetch_one(&mut *tx)
        .await
        .context("failed to place a batch of older audit rows")?;
    if let (Some(created), Some(row)) = (created, row) {
        sqlx::query("UPDATE audit_placing SET created = $2, row_id = $3 WHERE name = $1")
            .bind(key)
            .bind(created)
            .bind(row)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok((u64::try_from(placed).unwrap_or_default(), read))
}
