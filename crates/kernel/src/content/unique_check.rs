//! Making a field unique when it already holds values.
//!
//! A definition that turns `unique` on, or changes its rule, for a field with values
//! starts a check, in the database (`item_unique_definition_guard`), whatever wrote it:
//! the definition is stored without `unique`, and a row of `item_unique_check` says what
//! was asked. One check belongs to one field of a site's own type, or of the shared row,
//! whose values are then those of every site that reads it, each site's apart.
//!
//! The kernel's jobs ([`UniqueCheckExecutor`]) then claim every value in `item_unique`,
//! walking each site's items in the order of their ids, their open stage revisions with
//! them, at most [`BATCH`] items in one transaction. Every write claims too meanwhile
//! (`asked_of`), so a value the walk has passed cannot be taken again, and the walk and
//! a write meet at the primary key. At the end either nothing was held twice, and the
//! setting is stored and the check removed in one transaction
//! (`ContentTypeRegistry::finish_unique`), or the check keeps the items that hold a
//! value twice, and no claim.
//!
//! **Locks.** A batch locks its check, then its items (`FOR SHARE`), then claims, and
//! waits for none of them longer than `PATIENCE`: it gives way and is tried again, so a
//! save waits for one batch at most, and never for the walk. The lock
//! `item_unique:<type>` is held alone when a check starts and when it ends, after the
//! type's row and the check; a write of an item holds it shared, after the item's row.
//! The order of all the locks of a type and its items is in
//! `docs/design/Design-Content-Model.md`, under "Unique fields".
//!
//! No value is stored in the check's tables, nor logged: the list of duplicates
//! ([`duplicates`]) reads the values from the items, as its viewer may see them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use super::ContentTypeRegistry;
use super::unique::UniqueField;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{Item, ItemType};
use crate::tap::UserContext;

/// Reserved `plugin_queue.plugin_name` of the checks' jobs.
pub const QUEUE_PLUGIN: &str = crate::plugin::names::KERNEL_UNIQUE_CHECK;

/// The one queue of [`QUEUE_PLUGIN`].
pub const QUEUE_NAME: &str = "unique_check";

/// The most items one transaction walks.
pub const BATCH: usize = 1000;

/// The most items one transaction looks at to find those of the type.
const WINDOW: i64 = 10_000;

/// The most sites one transaction passes, and the most claims it deletes.
const SITES: usize = 200;
const DELETED: i64 = 5_000;

/// How long a batch waits for a lock a save holds (milliseconds).
const PATIENCE: u64 = 100;

/// How long somebody who checks again or cancels waits for a lock (milliseconds).
const WAIT: u64 = 500;

/// How long one job works before it leaves the rest to the next.
const JOB: Duration = Duration::from_secs(5);

/// How often in a row a job tries a batch that had to give way.
const TRIES: usize = 3;

/// How many values of a site the list holds, and how many items of each. One more of
/// each is stored than is shown, to say that there are more.
pub const LISTED: i32 = 100;
const ITEMS_LISTED: i64 = 10;

// =============================================================================
// Starting
// =============================================================================

/// What a definition without `unique` means for a check of the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writer {
    /// Nothing: a change of something else, or a plugin's declaration.
    Keep,
    /// It is turned off: the writer gives the whole definition. Asking again for a field
    /// whose check found duplicates checks it again.
    Replace,
}

/// Let the definitions written in `conn`'s transaction start checks: without it the
/// database refuses `unique` on a field with values, as it does for an older release.
pub(crate) async fn may_start(conn: &mut PgConnection, writer: Writer) -> Result<()> {
    sqlx::query("SELECT set_config('trovato.unique_check', $1, true)")
        .bind(match writer {
            Writer::Keep => "keep",
            Writer::Replace => "replace",
        })
        .execute(&mut *conn)
        .await
        .context("failed to say that a check may start")?;
    Ok(())
}

/// Have the next write of the type's definition in `conn`'s transaction stop a check of
/// `field`, as somebody chose: a definition without `unique` does not say so by itself.
pub(crate) async fn stop_with_write(conn: &mut PgConnection, field: &str) -> Result<()> {
    sqlx::query("SELECT set_config('trovato.unique_check_stop', $1, true)")
        .bind(field)
        .execute(&mut *conn)
        .await
        .context("failed to say that a check is to stop")?;
    Ok(())
}

/// Whether a check was started or stopped in `conn`'s transaction, which then has to be
/// committed though the definition is as it was.
pub(crate) async fn changed(conn: &mut PgConnection) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT COALESCE(current_setting('trovato.unique_check_changed', true), '') = 'yes'",
    )
    .fetch_one(&mut *conn)
    .await
    .context("failed to ask whether a check started")
}

/// The SQL of what the checks running for the type `$1` ask of its fields, as
/// `{field: unique}`, or NULL: `own` says whether the type is the own one of `site`.
pub(crate) fn asked_sql(own: &str, site: &str) -> String {
    format!(
        "(SELECT jsonb_object_agg(c.field, c.asked) FROM item_unique_check c \
          WHERE c.item_type = $1 AND c.state = 'checking' AND NOT c.clearing \
            AND c.tenant_id IS NOT DISTINCT FROM CASE WHEN {own} THEN {site} END)"
    )
}

/// Have `definitions` ask what the checks running ask (`asked`, from [`asked_sql`]), so
/// that a write claims the values of a field being checked as of a unique one. The names
/// of those fields.
pub(crate) fn asked_of(
    definitions: &mut [FieldDefinition],
    asked: Option<Value>,
) -> BTreeSet<String> {
    let mut checked = BTreeSet::new();
    let Some(Value::Object(asked)) = asked else {
        return checked;
    };
    for field in definitions {
        if let Some(unique) = asked.get(&field.field_name) {
            ask(&mut field.settings, unique);
            checked.insert(field.field_name.clone());
        }
    }
    checked
}

/// The settings of `field` with what a check of it among `checks` asks.
pub(crate) fn asking(field: &FieldDefinition, checks: &[UniqueCheck]) -> Value {
    let mut settings = field.settings.clone();
    let of = checks.iter().find(|check| check.field == field.field_name);
    if let Some(check) = of.filter(|check| check.state() == State::Checking) {
        ask(&mut settings, &check.asked);
    }
    settings
}

/// Set `constraints.unique` in a field's `settings`.
pub(crate) fn ask(settings: &mut Value, unique: &Value) {
    if !settings.is_object() {
        *settings = json!({});
    }
    if !settings["constraints"].is_object() {
        settings["constraints"] = json!({});
    }
    settings["constraints"]["unique"] = unique.clone();
}

/// `settings` of a type of `site` (the shared row for `None`) with what its running
/// checks ask, for a rule that holds for a field being checked as for a unique one.
pub(crate) async fn with_asked(
    conn: &mut PgConnection,
    site: Option<Uuid>,
    type_name: &str,
    settings: &Value,
) -> Result<Value> {
    let asked: Vec<(String, Value)> = sqlx::query_as(
        "SELECT field, asked FROM item_unique_check \
         WHERE item_type = $1 AND tenant_id IS NOT DISTINCT FROM $2 AND state = 'checking'",
    )
    .bind(type_name)
    .bind(site)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the checks of unique fields")?;
    let mut settings = settings.clone();
    let fields = settings.get_mut("fields").and_then(Value::as_array_mut);
    for field in fields.into_iter().flatten() {
        let name = field.get("field_name").and_then(Value::as_str);
        let Some((_, unique)) = asked.iter().find(|(f, _)| Some(f.as_str()) == name) else {
            continue;
        };
        if !field["settings"].is_object() {
            field["settings"] = json!({});
        }
        ask(&mut field["settings"], &unique.clone());
    }
    Ok(settings)
}

// =============================================================================
// A check
// =============================================================================

/// A field of a profile that not everybody sees any more, which no check may start for.
#[derive(Debug, thiserror::Error)]
#[error("{}", super::profile_kind::UNIQUE_AND_CLOSED)]
pub struct ClosedField;

/// A check could not be started, run again or cancelled: a long transaction saves items of
/// the type, and it is not waited for, because every other save would wait as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "Nothing was changed: items of this type are being saved, or the type itself is. When that \
     goes on for long, as in an import, wait until it is done, then try again."
)]
pub struct Busy;

/// `error` as [`Busy`] when a lock was not free in time.
pub(crate) fn told_busy(error: anyhow::Error) -> anyhow::Error {
    if is_busy(&error) { Busy.into() } else { error }
}

/// Where a check is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// It is walking the items.
    Checking,
    /// It ended, and values are held twice.
    Duplicates,
    /// It was stopped, and its claims are being deleted.
    Stopping,
}

/// A check of one field.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UniqueCheck {
    /// The check.
    pub id: Uuid,
    /// The site whose own type it is of; `None` for the row several sites read.
    pub tenant_id: Option<Uuid>,
    /// The type.
    pub item_type: String,
    /// The field.
    pub field: String,
    /// `unique` as it was asked for.
    pub asked: Value,
    state: String,
    clearing: bool,
    at_site: Option<Uuid>,
    at_item: Option<Uuid>,
    walked: bool,
    /// How many items were walked.
    pub checked: i64,
    found: Value,
}

const COLUMNS: &str = "c.id, c.tenant_id, c.item_type, c.field, c.asked, c.state, c.clearing, \
                       c.at_site, c.at_item, c.walked, c.checked, c.found";

impl UniqueCheck {
    /// Where it is.
    pub fn state(&self) -> State {
        match self.state.as_str() {
            "duplicates" => State::Duplicates,
            "stopping" => State::Stopping,
            _ => State::Checking,
        }
    }

    /// How many values are held twice, on `site` or on every one it is of.
    pub fn found(&self, site: Option<Uuid>) -> i64 {
        let counts = self.found.as_object();
        counts
            .into_iter()
            .flatten()
            .filter(|(of, _)| site.is_none_or(|site| of.parse() == Ok(site)))
            .filter_map(|(_, n)| n.as_i64())
            .sum()
    }

    /// Whether the request may start it again or cancel it: a check of the row several
    /// sites read is not one site's.
    pub fn is_ours(&self) -> bool {
        self.tenant_id.is_some() || crate::tenant_scope::site_host_tenant().is_none()
    }

    /// The check of `field` of the type `type_name` the request's site reads.
    pub async fn find(pool: &PgPool, type_name: &str, field: &str) -> Result<Option<Self>> {
        let of = Self::of_type(pool, type_name).await?;
        Ok(of.into_iter().find(|check| check.field == field))
    }

    /// The checks of the type `type_name` the request's site reads, by field; one that
    /// was stopped is none.
    pub async fn of_type(pool: &PgPool, type_name: &str) -> Result<Vec<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM item_type_of($2, $1) t \
             JOIN item_unique_check c ON c.item_type = $1 \
              AND c.tenant_id IS NOT DISTINCT FROM CASE WHEN t.own THEN $2 END \
             WHERE c.state <> 'stopping' ORDER BY c.field"
        )))
        .bind(type_name)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(pool)
        .await
        .context("failed to read the checks of unique fields")
    }

    /// The check of `field` of the row several sites read, where the main site has a type
    /// of its own instead: none of the main site's, and nobody else may change it.
    pub async fn of_others(pool: &PgPool, type_name: &str, field: &str) -> Result<Option<Self>> {
        if crate::tenant_scope::site_host_tenant().is_some() {
            return Ok(None);
        }
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM item_unique_check c \
             WHERE c.item_type = $1 AND c.field = $2 AND c.tenant_id IS NULL \
               AND c.state <> 'stopping' AND NOT item_unique_reads(NULL, $1, $3)"
        )))
        .bind(type_name)
        .bind(field)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_optional(pool)
        .await
        .context("failed to read the check of the type other sites read")
    }

    /// Whether it has walked an item yet.
    pub fn has_begun(&self) -> bool {
        self.walked || self.at_site.is_some() && !self.clearing
    }

    /// The checks that run now for the types the request's site reads, by type and field.
    ///
    /// # Errors
    ///
    /// A failed read.
    pub async fn running(pool: &PgPool) -> Result<Vec<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM item_unique_check c, LATERAL item_type_of($1, c.item_type) t \
             WHERE c.state = 'checking' \
               AND c.tenant_id IS NOT DISTINCT FROM CASE WHEN t.own THEN $1 END \
             ORDER BY c.item_type, c.field"
        )))
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(pool)
        .await
        .context("failed to read the checks of unique fields")
    }

    /// Check again from the start; `false` when it is none that found duplicates.
    ///
    /// # Errors
    ///
    /// [`ClosedField`], [`Busy`], or a statement's failure.
    pub async fn again(&self, pool: &PgPool) -> Result<bool> {
        self.start_over(pool).await.map_err(told_busy)
    }

    async fn start_over(&self, pool: &PgPool) -> Result<bool> {
        let mut tx = self.begin_change(pool).await?;
        // A profile's field may have been closed since it was asked for.
        if self.item_type == super::kind::PROFILE_TYPE {
            let now = definition_of(&mut tx, self).await?;
            if now.is_some_and(|f| super::profile_kind::makes_closed_unique(None, &f.settings)) {
                return Err(ClosedField.into());
            }
        }
        let held = self.lock_ended(&mut tx).await?;
        if held {
            sqlx::query(
                "UPDATE item_unique_check SET state = 'checking', \
                    clearing = item_unique_claimed(tenant_id, item_type, field), \
                    at_site = NULL, at_item = NULL, walked = FALSE, checked = 0, found = '{}', \
                    started = now(), ended = NULL \
                 WHERE id = $1",
            )
            .bind(self.id)
            .execute(&mut *tx)
            .await
            .context("failed to start the check again")?;
            sqlx::query("DELETE FROM item_unique_duplicate WHERE check_id = $1")
                .bind(self.id)
                .execute(&mut *tx)
                .await
                .context("failed to forget the duplicates")?;
        }
        tx.commit().await.context("failed to commit")?;
        Ok(held)
    }

    /// Stop it, or forget what it found: the field stays as it is, and its claims go in
    /// the background.
    ///
    /// # Errors
    ///
    /// [`Busy`], or a statement's failure.
    pub async fn cancel(&self, pool: &PgPool) -> Result<bool> {
        let stopped = async {
            let mut tx = self.begin_change(pool).await?;
            let stopped = stop(&mut tx, self.id, &self.item_type).await?;
            tx.commit().await.context("failed to commit")?;
            anyhow::Ok(stopped)
        };
        stopped.await.map_err(told_busy)
    }

    /// A transaction that changes the check, its type's row locked before the check and the
    /// lock of the type's items, as a write of the type takes them. It waits for no lock
    /// longer than [`WAIT`].
    async fn begin_change(
        &self,
        pool: &PgPool,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
        let mut tx = pool.begin().await.context("failed to begin")?;
        wait_shortly(&mut tx).await?;
        ItemType::wait_for_site_deletions(&mut tx).await?;
        ItemType::lock_settings(&mut tx, self.tenant_id, &self.item_type).await?;
        Ok(tx)
    }

    /// Lock it, and the type's writes out, when it is one that found duplicates.
    async fn lock_ended(&self, conn: &mut PgConnection) -> Result<bool> {
        let held: Option<bool> = sqlx::query_scalar(
            "SELECT TRUE FROM item_unique_check WHERE id = $1 AND state = 'duplicates' FOR UPDATE",
        )
        .bind(self.id)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to lock the check")?;
        if held.is_some() {
            lock_type(conn, &self.item_type).await?;
        }
        Ok(held.is_some())
    }
}

/// Have the transaction of `conn` wait for no lock longer than [`WAIT`].
pub(crate) async fn wait_shortly(conn: &mut PgConnection) -> Result<()> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SET LOCAL lock_timeout = '{WAIT}ms'"
    )))
    .execute(&mut *conn)
    .await
    .context("failed to bound the wait for a lock")?;
    Ok(())
}

/// Stop the check `id` of a field of `item_type`, on `conn`.
pub(crate) async fn stop(conn: &mut PgConnection, id: Uuid, item_type: &str) -> Result<bool> {
    let held: Option<bool> = sqlx::query_scalar(
        "SELECT TRUE FROM item_unique_check WHERE id = $1 AND state <> 'stopping' FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to lock the check")?;
    if held.is_none() {
        return Ok(false);
    }
    lock_type(conn, item_type).await?;
    sqlx::query(
        "UPDATE item_unique_check SET state = 'stopping', clearing = TRUE, at_site = NULL \
         WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *conn)
    .await
    .context("failed to stop the check")?;
    Ok(true)
}

/// Wait for the writes of `item_type`'s items under way, and keep the next out until the
/// transaction ends: each then reads the check as it is. It gives up after the
/// transaction's `lock_timeout`, or half a second without one.
async fn lock_type(conn: &mut PgConnection, item_type: &str) -> Result<()> {
    sqlx::query("SELECT item_unique_alone($1)")
        .bind(item_type)
        .execute(&mut *conn)
        .await
        .context("failed to take the type's unique lock")?;
    Ok(())
}

// =============================================================================
// The walk
// =============================================================================

/// What one transaction of a check did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Something, and there is more.
    More,
    /// There is nothing to do, or another worker does it.
    Done,
}

/// Runs the checks.
#[derive(Clone)]
pub struct UniqueCheckExecutor {
    pool: PgPool,
    types: Arc<ContentTypeRegistry>,
}

impl UniqueCheckExecutor {
    /// An executor on `pool`, storing what it finds through `types`.
    pub fn new(pool: PgPool, types: Arc<ContentTypeRegistry>) -> Self {
        Self { pool, types }
    }

    /// Queue a job for every check that has something to do and none: one just started,
    /// and one whose job died.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn queue_waiting(&self) -> Result<()> {
        let waiting: Vec<Uuid> = sqlx::query_scalar(
            "SELECT c.id FROM item_unique_check c \
             WHERE (c.state <> 'duplicates' OR c.clearing) \
               AND NOT EXISTS (SELECT 1 FROM plugin_queue q \
                               WHERE q.plugin_name = $1 AND q.status IN ('ready', 'claimed') \
                                 AND q.payload ->> 'check' = c.id::text) \
             ORDER BY c.started",
        )
        .bind(QUEUE_PLUGIN)
        .fetch_all(&self.pool)
        .await
        .context("failed to look for checks to run")?;
        for id in waiting {
            self.queue(id, 0).await?;
        }
        Ok(())
    }

    async fn queue(&self, check: Uuid, delay_secs: i64) -> Result<()> {
        let payload = json!({ "v": crate::batch::JOB_FORMAT, "check": check });
        crate::host::enqueue_kernel_job(
            &self.pool,
            QUEUE_PLUGIN,
            QUEUE_NAME,
            &payload,
            0,
            delay_secs,
        )
        .await
        .context("failed to queue a check's job")
    }

    /// Run one job of `check`: batches, until it ends or the job has worked `JOB`, when
    /// the next job goes on.
    ///
    /// # Errors
    ///
    /// A statement's failure, which the queue retries. What was walked is kept.
    pub async fn run(&self, check: Uuid) -> Result<()> {
        let until = Instant::now() + JOB;
        let mut gave_way = 0;
        loop {
            match self.step(check).await {
                Ok(Step::Done) => return Ok(()),
                Ok(Step::More) => gave_way = 0,
                Err(e) if is_busy(&e) => {
                    gave_way += 1;
                    if gave_way >= TRIES {
                        return self.queue(check, 1).await;
                    }
                    tokio::time::sleep(Duration::from_millis(PATIENCE)).await;
                }
                Err(e) => return Err(e),
            }
            if Instant::now() >= until {
                return self.queue(check, 0).await;
            }
        }
    }

    /// One transaction of `check`. Another worker on it finds it locked, and leaves it.
    async fn step(&self, check: Uuid) -> Result<Step> {
        let mut tx = self.pool.begin().await.context("failed to begin")?;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SET LOCAL lock_timeout = '{PATIENCE}ms'"
        )))
        .execute(&mut *tx)
        .await
        .context("failed to bound the wait for a lock")?;
        let held: Option<UniqueCheck> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM item_unique_check c WHERE c.id = $1 FOR UPDATE SKIP LOCKED"
        )))
        .bind(check)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to lock the check")?;
        let Some(mut held) = held else {
            return Ok(Step::Done);
        };
        let step = if held.clearing {
            clear(&mut tx, &held).await?
        } else if held.state() != State::Checking {
            Step::Done
        } else if !held.walked {
            walk(&mut tx, &mut held).await?;
            Step::More
        } else if found_in_scope(&mut tx, &held).await? {
            lock_type(&mut tx, &held.item_type).await?;
            sqlx::query(
                "UPDATE item_unique_check SET state = 'duplicates', clearing = TRUE, \
                    at_site = NULL, ended = now() WHERE id = $1",
            )
            .bind(held.id)
            .execute(&mut *tx)
            .await
            .context("failed to end the check")?;
            tracing::info!(
                content_type = %held.item_type, field = %held.field,
                "a field is not unique: items hold the same value"
            );
            Step::More
        } else {
            // The type's row is locked before the check.
            tx.rollback().await.context("failed to let the check go")?;
            self.types.finish_unique(&held, PATIENCE).await?;
            return Ok(Step::Done);
        };
        tx.commit().await.context("failed to commit")?;
        Ok(step)
    }
}

/// Whether a statement gave up on a lock, or was chosen to end a deadlock.
fn is_busy(error: &anyhow::Error) -> bool {
    error.chain().any(|e| {
        e.downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(sqlx::error::DatabaseError::code)
            .is_some_and(|code| code == "55P03" || code == "40P01")
    })
}

/// Whether a site the check is of holds a value twice. One that made the type its own
/// since is none of them.
async fn found_in_scope(conn: &mut PgConnection, check: &UniqueCheck) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jsonb_object_keys($3) t \
                        WHERE item_unique_reads($1, $2, t::uuid))",
    )
    .bind(check.tenant_id)
    .bind(&check.item_type)
    .bind(&check.found)
    .fetch_one(&mut *conn)
    .await
    .context("failed to read what the check found")
}

/// The site the check goes on at: the one it reached, or the next one when that has made
/// the type its own since. What is claimed there then is its own type's. The check is
/// locked, and a site's first change of the type waits for that, so the answer holds
/// until the transaction ends.
async fn current_site(conn: &mut PgConnection, check: &UniqueCheck) -> Result<Option<Uuid>> {
    let Some(at) = check.at_site else {
        return next_site(conn, check, None).await;
    };
    let reads: bool = sqlx::query_scalar("SELECT item_unique_reads($1, $2, $3)")
        .bind(check.tenant_id)
        .bind(&check.item_type)
        .bind(at)
        .fetch_one(&mut *conn)
        .await
        .context("failed to ask whether a site still reads the type")?;
    if reads {
        return Ok(Some(at));
    }
    next_site(conn, check, Some(at)).await
}

/// The next site after `after` whose type the check is of.
async fn next_site(
    conn: &mut PgConnection,
    check: &UniqueCheck,
    after: Option<Uuid>,
) -> Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT t.id FROM tenant t \
         WHERE ($3::uuid IS NULL OR t.id > $3) AND ($1::uuid IS NULL OR t.id = $1) \
           AND item_unique_reads($1, $2, t.id) \
         ORDER BY t.id LIMIT 1",
    )
    .bind(check.tenant_id)
    .bind(&check.item_type)
    .bind(after)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to find the next site")
}

/// Delete some of the claims of an earlier check, or of this one once it ended. With none
/// left a stopped check goes, and any other goes on.
async fn clear(conn: &mut PgConnection, check: &UniqueCheck) -> Result<Step> {
    let mut site = current_site(conn, check).await?;
    for _ in 0..SITES {
        let Some(of) = site else { break };
        let deleted = sqlx::query(
            "DELETE FROM item_unique WHERE tenant_id = $1 AND item_type = $2 AND field = $3 \
             AND value_key IN (SELECT value_key FROM item_unique \
                 WHERE tenant_id = $1 AND item_type = $2 AND field = $3 \
                 ORDER BY value_key LIMIT $4)",
        )
        .bind(of)
        .bind(&check.item_type)
        .bind(&check.field)
        .bind(DELETED)
        .execute(&mut *conn)
        .await
        .context("failed to delete a check's claims")?
        .rows_affected();
        if deleted > 0 {
            break;
        }
        site = next_site(conn, check, Some(of)).await?;
    }
    if site.is_none() && check.state() == State::Checking {
        // From here on saves claim: those under way commit first, and are walked.
        lock_type(conn, &check.item_type).await?;
    }
    let (sql, at) = match (site, check.state()) {
        (Some(site), _) => (
            "UPDATE item_unique_check SET at_site = $2 WHERE id = $1",
            Some(site),
        ),
        (None, State::Stopping) => (
            "DELETE FROM item_unique_check WHERE id = $1 AND $2::uuid IS NULL",
            None,
        ),
        (None, _) => (
            "UPDATE item_unique_check SET clearing = FALSE, at_site = $2 WHERE id = $1",
            None,
        ),
    };
    sqlx::query(sql)
        .bind(check.id)
        .bind(at)
        .execute(&mut *conn)
        .await
        .context("failed to record what was deleted")?;
    Ok(Step::More)
}

/// The statement that reads the next items of a site, by their id: `$1` the site, `$2`
/// the last item read, `$3` how many, `$4` the type.
pub const WALK_SQL: &str =
    "SELECT id, type = $4 FROM item WHERE tenant_id = $1 AND id > $2 ORDER BY id LIMIT $3";

/// A value of an item: its key, the item, and the stage whose revision holds it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Held {
    key: String,
    item: Uuid,
    stage: Option<Uuid>,
}

/// Walk the next items: at most [`BATCH`] of the type.
async fn walk(conn: &mut PgConnection, check: &mut UniqueCheck) -> Result<()> {
    let mut looked = 0;
    let site = current_site(conn, check).await?;
    if site != check.at_site {
        check.at_site = site;
        check.at_item = None;
    }
    for _ in 0..SITES {
        let Some(site) = check.at_site else {
            check.walked = true;
            break;
        };
        let mut ids: Vec<Uuid> = Vec::new();
        let mut ended = false;
        while !ended && looked < WINDOW && ids.len() < BATCH {
            let room = (BATCH - ids.len()) as i64;
            let window: Vec<(Uuid, bool)> = sqlx::query_as(WALK_SQL)
                .bind(site)
                .bind(check.at_item.unwrap_or_default())
                .bind(room)
                .bind(&check.item_type)
                .fetch_all(&mut *conn)
                .await
                .context("failed to read the next items")?;
            looked += window.len() as i64;
            ended = (window.len() as i64) < room;
            check.at_item = window.last().map(|(id, _)| *id).or(check.at_item);
            ids.extend(window.iter().filter(|(_, ours)| *ours).map(|(id, _)| *id));
        }
        if !ids.is_empty() {
            claim_items(conn, check, site, &ids).await?;
            check.checked += ids.len() as i64;
        }
        if ended {
            check.at_item = None;
            check.at_site = next_site(conn, check, Some(site)).await?;
            check.walked = check.at_site.is_none();
        }
        if check.walked || !ids.is_empty() || looked >= WINDOW {
            break;
        }
    }
    sqlx::query(
        "UPDATE item_unique_check SET at_site = $2, at_item = $3, walked = $4, checked = $5, \
            found = $6 WHERE id = $1",
    )
    .bind(check.id)
    .bind(check.at_site)
    .bind(check.at_item)
    .bind(check.walked)
    .bind(check.checked)
    .bind(&check.found)
    .execute(&mut *conn)
    .await
    .context("failed to record how far the check is")?;
    Ok(())
}

/// Claim what the items `ids` of `site` hold, in their rows and in their open stage
/// revisions, as they are once no save of them is under way.
async fn claim_items(
    conn: &mut PgConnection,
    check: &mut UniqueCheck,
    site: Uuid,
    ids: &[Uuid],
) -> Result<()> {
    let Some(definition) = definition_of(conn, check).await? else {
        return Ok(());
    };
    let Some(unique) = UniqueField::of(&definition) else {
        return Ok(());
    };
    let rows: Vec<(Uuid, Uuid, Option<Value>)> = sqlx::query_as(
        "SELECT id, stage_id, fields -> $4 FROM item \
         WHERE id = ANY($1) AND tenant_id = $2 AND type = $3 ORDER BY id FOR SHARE",
    )
    .bind(ids)
    .bind(site)
    .bind(&check.item_type)
    .bind(&check.field)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the items")?;
    let locked: Vec<Uuid> = rows.iter().map(|(id, ..)| *id).collect();
    let pending: Vec<(Uuid, Uuid, Option<Value>)> = sqlx::query_as(
        "SELECT p.item_id, p.stage_id, r.fields -> $2 FROM stage_item_revision p \
         JOIN item_revision r ON r.id = p.revision_id WHERE p.item_id = ANY($1)",
    )
    .bind(&locked)
    .bind(&check.field)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the items' open revisions")?;
    let mut held: BTreeMap<(String, Uuid), Option<Uuid>> = BTreeMap::new();
    for (item, stage, value) in rows.into_iter().chain(pending) {
        let stage = Some(stage).filter(|stage| *stage != LIVE_STAGE_ID);
        for key in keys(&unique, value.as_ref()) {
            // The row's comes first, and a value it holds too is the row's.
            held.entry((key, item)).or_insert(stage);
        }
    }
    let held: Vec<Held> = held
        .into_iter()
        .map(|((key, item), stage)| Held { key, item, stage })
        .collect();
    let twice = claim(conn, check, site, held).await?;
    if !twice.is_empty() {
        record(conn, check, site, twice).await?;
    }
    Ok(())
}

/// The distinct keys of a field's stored `value`.
fn keys(unique: &UniqueField<'_>, value: Option<&Value>) -> BTreeSet<String> {
    super::field_value::form_values(value)
        .into_iter()
        .filter_map(|value| unique.value_key(value))
        .collect()
}

/// The field as its type defines it now, asking what the check asks; `None` once it is
/// gone.
async fn definition_of(
    conn: &mut PgConnection,
    check: &UniqueCheck,
) -> Result<Option<FieldDefinition>> {
    let kind: Option<Value> = sqlx::query_scalar(
        "SELECT x FROM (SELECT settings FROM site_item_type \
                        WHERE tenant_id = $1 AND type = $2 \
                        UNION ALL SELECT settings FROM item_type \
                        WHERE $1::uuid IS NULL AND type = $2) t, \
              jsonb_array_elements(t.settings -> 'fields') x \
         WHERE x ->> 'field_name' = $3 LIMIT 1",
    )
    .bind(check.tenant_id)
    .bind(&check.item_type)
    .bind(&check.field)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the field's definition")?;
    let Some(Ok(mut field)) = kind.map(serde_json::from_value::<FieldDefinition>) else {
        return Ok(None);
    };
    ask(&mut field.settings, &check.asked);
    Ok(Some(field))
}

/// Claim `held`, in the order of its keys, and answer what another item holds too: each
/// with that item, and the number the value has among those held twice.
async fn claim(
    conn: &mut PgConnection,
    check: &UniqueCheck,
    site: Uuid,
    held: Vec<Held>,
) -> Result<Vec<(Held, Uuid, Option<i32>)>> {
    let mut twice = Vec::new();
    // One claim of each key; a second item of this batch meets the first's.
    let mut wanted = held;
    for _ in 0..3 {
        let mut first: BTreeMap<&str, &Held> = BTreeMap::new();
        for one in &wanted {
            first.entry(&one.key).or_insert(one);
        }
        let keys: Vec<&str> = first.keys().copied().collect();
        let items: Vec<Uuid> = first.values().map(|h| h.item).collect();
        let stages: Vec<Option<Uuid>> = first.values().map(|h| h.stage).collect();
        sqlx::query(
            "INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id) \
             SELECT $1, $2, $3, u.* FROM unnest($4::text[], $5::uuid[], $6::uuid[]) u \
             ON CONFLICT DO NOTHING",
        )
        .bind(site)
        .bind(&check.item_type)
        .bind(&check.field)
        .bind(&keys)
        .bind(&items)
        .bind(&stages)
        .execute(&mut *conn)
        .await
        .context("failed to claim the items' values")?;
        let claims: HashMap<String, (Uuid, Option<i32>)> =
            sqlx::query_as::<_, (String, Uuid, Option<i32>)>(
                "SELECT value_key, item_id, contested FROM item_unique \
                 WHERE tenant_id = $1 AND item_type = $2 AND field = $3 AND value_key = ANY($4)",
            )
            .bind(site)
            .bind(&check.item_type)
            .bind(&check.field)
            .bind(&keys)
            .fetch_all(&mut *conn)
            .await
            .context("failed to read who holds the items' values")?
            .into_iter()
            .map(|(key, item, contested)| (key, (item, contested)))
            .collect();
        let mut released = Vec::new();
        for one in wanted {
            match claims.get(&one.key) {
                Some((item, _)) if *item == one.item => {}
                Some((item, contested)) => twice.push((one, *item, *contested)),
                // Released since the insert passed it by.
                None => released.push(one),
            }
        }
        if released.is_empty() {
            return Ok(twice);
        }
        wanted = released;
    }
    anyhow::bail!("values of a field being checked were released and taken again while it ran")
}

/// Count the values of `twice` that are new among those held twice, and remember which
/// items hold them: which value it is stays with the items.
async fn record(
    conn: &mut PgConnection,
    check: &mut UniqueCheck,
    site: Uuid,
    twice: Vec<(Held, Uuid, Option<i32>)>,
) -> Result<()> {
    let of = site.to_string();
    let mut found = check.found.get(&of).and_then(Value::as_i64).unwrap_or(0) as i32;
    let mut numbers: BTreeMap<String, i32> = BTreeMap::new();
    let (mut new_keys, mut new_numbers) = (Vec::new(), Vec::new());
    let mut rows: BTreeSet<(i32, Uuid)> = BTreeSet::new();
    for (one, holder, contested) in twice {
        let number = *numbers.entry(one.key).or_insert_with_key(|key| {
            contested.unwrap_or_else(|| {
                found += 1;
                new_keys.push(key.clone());
                new_numbers.push(found);
                found
            })
        });
        if number <= LISTED {
            rows.insert((number, holder));
            rows.insert((number, one.item));
        }
    }
    sqlx::query(
        "UPDATE item_unique u SET contested = n.number \
         FROM unnest($4::text[], $5::int[]) n(key, number) \
         WHERE u.tenant_id = $1 AND u.item_type = $2 AND u.field = $3 AND u.value_key = n.key",
    )
    .bind(site)
    .bind(&check.item_type)
    .bind(&check.field)
    .bind(&new_keys)
    .bind(&new_numbers)
    .execute(&mut *conn)
    .await
    .context("failed to number the values held twice")?;
    let (numbers, items): (Vec<i32>, Vec<Uuid>) = rows.into_iter().unzip();
    sqlx::query(
        "INSERT INTO item_unique_duplicate (check_id, tenant_id, value_no, item_id) \
         SELECT $1, $2, r.number, r.item \
         FROM (SELECT number, item, \
                      row_number() OVER (PARTITION BY number ORDER BY item) \
                      + (SELECT count(*) FROM item_unique_duplicate d \
                         WHERE d.check_id = $1 AND d.tenant_id = $2 AND d.value_no = number) AS n \
               FROM unnest($3::int[], $4::uuid[]) x(number, item)) r \
         WHERE r.n <= $5 ON CONFLICT DO NOTHING",
    )
    .bind(check.id)
    .bind(site)
    .bind(&numbers)
    .bind(&items)
    .bind(ITEMS_LISTED + 1)
    .execute(&mut *conn)
    .await
    .context("failed to remember the items that hold a value twice")?;
    if !check.found.is_object() {
        check.found = json!({});
    }
    check.found[&of] = json!(found);
    Ok(())
}

// =============================================================================
// The list
// =============================================================================

/// An item in the list, with the value it holds.
#[derive(Debug)]
pub struct Holder {
    /// The item, as its viewer may see it.
    pub item: Item,
    /// Whether the value is in an open revision of a stage, not in the item itself.
    pub in_stage: bool,
}

/// One value several items hold.
#[derive(Debug)]
pub struct HeldTwice {
    /// The value, as one of the items the viewer may see has it.
    pub value: Value,
    /// The site the items are on.
    pub site: Uuid,
    /// The items the viewer may see.
    pub items: Vec<Holder>,
    /// How many more there are in the list that the viewer may not see.
    pub hidden: usize,
    /// Whether even more items hold it than the list has.
    pub more: bool,
}

/// What a check found, for one viewer.
#[derive(Debug, Default)]
pub struct Duplicates {
    /// How many values were held twice when the check ended.
    pub total: i64,
    /// Those still held twice, of the first [`LISTED`], that the viewer may see.
    pub values: Vec<HeldTwice>,
    /// How many of them the viewer may not see.
    pub hidden: usize,
}

/// What `check` found, as `viewer` may see it on the request's site. A value shows only
/// through an item the viewer may view, in which they may view the field; any other is
/// counted. Every value is read from the items now, so one that was fixed is not listed.
///
/// # Errors
///
/// When the items cannot be read.
pub async fn duplicates(
    state: &crate::state::AppState,
    viewer: &UserContext,
    check: &UniqueCheck,
) -> Result<Duplicates> {
    let only = crate::tenant_scope::site_host_tenant();
    let mut list = Duplicates {
        total: check.found(only),
        ..Default::default()
    };
    let mut conn = state.db().acquire().await.context("no connection")?;
    let stored: Vec<(Uuid, i32, Uuid)> = sqlx::query_as(
        "SELECT d.tenant_id, d.value_no, d.item_id FROM item_unique_duplicate d \
         WHERE d.check_id = $1 AND ($2::uuid IS NULL OR d.tenant_id = $2) \
           AND item_unique_reads($3, $4, d.tenant_id) \
         ORDER BY d.tenant_id, d.value_no, d.item_id",
    )
    .bind(check.id)
    .bind(only)
    .bind(check.tenant_id)
    .bind(&check.item_type)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the items that hold a value twice")?;
    let Some(definition) = definition_of(&mut conn, check).await? else {
        return Ok(list);
    };
    let Some(unique) = UniqueField::of(&definition) else {
        return Ok(list);
    };
    let ids: Vec<Uuid> = stored.iter().map(|(.., id)| *id).collect();
    let revisions: Vec<(Uuid, Uuid, Option<Value>)> = sqlx::query_as(
        "SELECT p.item_id, p.stage_id, r.fields FROM stage_item_revision p \
         JOIN item_revision r ON r.id = p.revision_id WHERE p.item_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the items' open revisions")?;
    drop(conn);

    // Each item as it is, then as it reads in each stage that changed it.
    let rows: HashMap<Uuid, Item> = Item::find_by_ids(state.db(), &ids)
        .await?
        .into_iter()
        .filter(|item| item.item_type == check.item_type)
        .map(|item| (item.id, item))
        .collect();
    let mut holders: Vec<Holder> = rows
        .values()
        .map(|item| Holder {
            item: item.clone(),
            in_stage: false,
        })
        .collect();
    for (id, stage, fields) in revisions {
        if let (Some(item), Some(fields)) = (rows.get(&id), fields) {
            let mut item = item.clone();
            item.stage_id = stage;
            item.fields = fields;
            holders.push(Holder {
                item,
                in_stage: true,
            });
        }
    }
    // A profile's fields are of who administers accounts, whatever else may be seen.
    let barred = check.item_type == super::kind::PROFILE_TYPE
        && !viewer.is_admin()
        && !viewer.has_permission(crate::access::profile::ADMINISTER_USERS);
    let items: Vec<Item> = holders.iter().map(|h| h.item.clone()).collect();
    let allowed = state.items().access_batch(&items, "view", viewer).await;
    let field = [check.field.clone()];
    let mut by_item: HashMap<Uuid, Vec<(Holder, bool)>> = HashMap::new();
    for (holder, allowed) in holders.into_iter().zip(allowed) {
        let shown = allowed
            && !barred
            && state
                .items()
                .field_access_decisions_of(viewer, &holder.item, &field, "view")
                .await
                .get(&check.field)
                == Some(&true);
        let of = by_item.entry(holder.item.id).or_default();
        of.push((holder, shown));
    }

    let mut groups: BTreeMap<(Uuid, i32), Vec<Uuid>> = BTreeMap::new();
    for (site, number, item) in stored {
        groups.entry((site, number)).or_default().push(item);
    }
    let mut listed: BTreeSet<(Uuid, String)> = BTreeSet::new();
    for ((site, _), ids) in groups {
        let more = ids.len() as i64 > ITEMS_LISTED;
        // By key: which items hold it, the value as stored, and whether it may be seen.
        let mut held: BTreeMap<String, Vec<(Uuid, usize, Value)>> = BTreeMap::new();
        for id in ids {
            let mut seen = BTreeSet::new();
            for (at, (holder, _)) in by_item.get(&id).into_iter().flatten().enumerate() {
                for value in super::field_value::form_values(holder.item.fields.get(&check.field)) {
                    if let Some(key) = unique.value_key(value)
                        && seen.insert(key.clone())
                    {
                        held.entry(key).or_default().push((id, at, value.clone()));
                    }
                }
            }
        }
        for (key, mut of) in held {
            if of.len() < 2 || !listed.insert((site, key)) {
                continue;
            }
            of.truncate(ITEMS_LISTED as usize);
            let mut one = HeldTwice {
                value: Value::Null,
                site,
                items: Vec::new(),
                hidden: 0,
                more,
            };
            for (id, at, value) in of {
                let Some((holder, true)) = by_item.get(&id).and_then(|h| h.get(at)) else {
                    one.hidden += 1;
                    continue;
                };
                if one.items.is_empty() {
                    one.value = value;
                }
                one.items.push(Holder {
                    item: holder.item.clone(),
                    in_stage: holder.in_stage,
                });
            }
            if one.items.is_empty() {
                list.hidden += 1;
            } else {
                list.values.push(one);
            }
        }
    }
    Ok(list)
}

/// The check a job's payload names.
pub(crate) fn check_of(payload: &Value) -> Option<Uuid> {
    payload.get("check")?.as_str()?.parse().ok()
}
