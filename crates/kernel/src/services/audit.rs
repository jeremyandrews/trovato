//! Audit logging service, and the one helper every write service records
//! through.
//!
//! [`AuditService`] writes a row to the `trovato_audit_log` plugin's
//! `audit_log` table. [`AuditTrail`] is what the write services hold: it
//! records a content row through [`AuditService::log`] when that plugin is
//! enabled, and a security event through
//! [`SecurityAudit::emit`](crate::audit::SecurityAudit::emit) always. Who
//! acted, and from where, comes from the request the write is part of
//! ([`AuditActor`], scoped by `middleware::scope_audit_actor`), so no write
//! service needs a request in its signature to be audited. A write made
//! outside a request (cron, a queue job) has no request actor and records
//! the actor its caller passes, or none.
//!
//! Every row names its site (BG57s26): the one the request or job is on, the
//! main site outside one, or the one the caller names
//! ([`AuditTrail::record_on`]). A network administrator's row on a site names
//! nobody ([`NETWORK_ADMINISTRATOR`]); who it was is in `audit_network_actor`,
//! which the operator alone reads.

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Context, Result};
use parking_lot::RwLock;
use sqlx::PgPool;
use tracing::debug;
use uuid::Uuid;

use crate::audit::{SecurityAudit, SecurityEvent};

/// The plugin whose `audit_log` table content rows are written to.
pub const AUDIT_LOG_PLUGIN: &str = crate::plugin::names::AUDIT_LOG;

/// What a site shows in place of the name of a network administrator who
/// acted on it, on both its reports. The database function
/// `audit_without_person` writes the same words.
pub const NETWORK_ADMINISTRATOR: &str = "Network administrator";

/// The opening of a statement that writes an audit row of either kind
/// (`audit_log`, `tool_invocation`): whether the network acted on a site, and
/// the words that would say who. Its placeholders, bound by [`bind_actor`]:
/// `$1` the row's id, `$2` its site, `$3` the account that acted, `$4` the
/// address it came from, as it came, and `$5` whether it acted from outside the
/// site (the network's own screens, the command line).
///
/// An account acts as the network when it is not the site's own, one that is
/// gone included: a name nobody can vouch for is not shown. Each site has its
/// own `system` account, so what the site does by itself is its own. On the main site nothing is asked of `users`.
macro_rules! acting {
    () => {
        "WITH acting AS MATERIALIZED ( \
           SELECT $2::uuid <> '0193a5a0-0001-7000-8000-000000000001'::uuid \
              AND ($5::bool OR ($3::uuid IS NOT NULL \
                   AND $3::uuid <> '00000000-0000-0000-0000-000000000000'::uuid \
                   AND NOT EXISTS (SELECT 1 FROM users u WHERE u.id = $3::uuid \
                        AND u.tenant_id = $2::uuid))) AS network \
         ), person AS MATERIALIZED ( \
           SELECT a.network, ARRAY[$3::text, $4::text, u.name::text, u.mail::text, \
                                   u.display_name::text] AS words \
           FROM acting a LEFT JOIN users u ON a.network AND u.id = $3::uuid) "
    };
}
pub(crate) use acting;

/// One statement being bound.
type Statement<'q> = sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>;

/// Bind the five placeholders of [`acting!`], in its order.
pub(crate) fn bind_actor<'q>(
    sql: &'static str,
    row: Uuid,
    site: Uuid,
    user: Option<Uuid>,
    from: &'q str,
) -> Statement<'q> {
    sqlx::query(sql)
        .bind(row)
        .bind(site)
        .bind(user)
        .bind(from)
        .bind(site != crate::tenant_scope::write_tenant())
}

/// A content audit row to write.
pub(crate) struct NewRow<'a> {
    /// The site it is of.
    pub site: Uuid,
    pub action: &'a str,
    pub entity_type: &'a str,
    pub entity_id: &'a str,
    pub user_id: Option<Uuid>,
    /// The client address as it came.
    pub from: &'a str,
    /// What of that address is stored.
    pub ip_address: &'a str,
    pub details: &'a serde_json::Value,
}

/// Write one row of `audit_log`, in one statement, on whatever `executor` is.
pub(crate) async fn insert<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    row: NewRow<'_>,
) -> sqlx::Result<()> {
    // A v7 id, so rows written in the same second still read back in the
    // order they were written.
    bind_actor(
        concat!(
            acting!(),
            ", actor AS (INSERT INTO audit_network_actor \
                 (row_id, tenant_id, user_id, ip_address, entity_id, details) \
               SELECT $1, $2, $3, $6, $9, $10 FROM person WHERE network) \
             INSERT INTO audit_log (id, tenant_id, by_network, action, entity_type, entity_id, \
                                    user_id, ip_address, details, created) \
             SELECT $1, $2, network, $7, $8, \
                    CASE WHEN network AND audit_names_person($9, words) THEN '' ELSE $9 END, \
                    CASE WHEN NOT network THEN $3 END, \
                    CASE WHEN network THEN '' ELSE $6 END, \
                    CASE WHEN network THEN audit_without_person($10, words) ELSE $10 END, \
                    EXTRACT(EPOCH FROM NOW())::bigint \
             FROM person"
        ),
        Uuid::now_v7(),
        row.site,
        row.user_id,
        row.from,
    )
    .bind(row.ip_address)
    .bind(row.action)
    .bind(row.entity_type)
    .bind(row.entity_id)
    .bind(row.details)
    .execute(executor)
    .await?;
    Ok(())
}

/// Forget who acted in the rows that are gone: pruned, erased, or dropped with
/// the audit log's table. Returns how many.
///
/// # Errors
///
/// A database failure.
pub async fn sweep_network_actors(pool: &PgPool) -> Result<u64> {
    let audited: bool = sqlx::query_scalar("SELECT to_regclass('audit_log') IS NOT NULL")
        .fetch_one(pool)
        .await
        .context("failed to look for the audit log")?;
    let sql = if audited {
        "DELETE FROM audit_network_actor n \
         WHERE NOT EXISTS (SELECT 1 FROM tool_invocation t WHERE t.id = n.row_id) \
           AND NOT EXISTS (SELECT 1 FROM audit_log a WHERE a.id = n.row_id)"
    } else {
        "DELETE FROM audit_network_actor n \
         WHERE NOT EXISTS (SELECT 1 FROM tool_invocation t WHERE t.id = n.row_id)"
    };
    Ok(sqlx::query(sql)
        .execute(pool)
        .await
        .context("failed to forget who acted in rows that are gone")?
        .rows_affected())
}

/// Audit logging service.
#[derive(Clone)]
pub struct AuditService {
    pool: PgPool,
    ip_storage: crate::client_addr::ClientIpStorage,
}

impl AuditService {
    /// Create a new audit service, storing client addresses in full.
    pub fn new(pool: PgPool) -> Self {
        Self::with_ip_storage(pool, crate::client_addr::ClientIpStorage::Full)
    }

    /// Create a new audit service that stores of each client address only what
    /// `ip_storage` (`CLIENT_IP_STORAGE`) allows. The column is `NOT NULL`, so
    /// "nothing" is the empty string.
    pub fn with_ip_storage(pool: PgPool, ip_storage: crate::client_addr::ClientIpStorage) -> Self {
        Self { pool, ip_storage }
    }

    /// Log an auditable action on `site`.
    pub async fn log(
        &self,
        site: Uuid,
        action: &str,
        entity_type: &str,
        entity_id: &str,
        user_id: Option<Uuid>,
        ip_address: &str,
        details: serde_json::Value,
    ) -> Result<()> {
        // Anything that is not an address is stored as `"invalid"`, never
        // verbatim. A write with no request behind it (cron, the command
        // line) has no address at all, which is stored as nothing.
        let stored = if ip_address.is_empty() {
            String::new()
        } else {
            self.ip_storage.apply(ip_address).unwrap_or_default()
        };
        insert(
            &self.pool,
            NewRow {
                site,
                action,
                entity_type,
                entity_id,
                user_id,
                from: ip_address,
                ip_address: &stored,
                details: &details,
            },
        )
        .await
        .context("failed to write audit log")?;

        debug!(
            action = %action,
            entity_type = %entity_type,
            entity_id = %entity_id,
            "audit log entry created"
        );

        Ok(())
    }

    /// Cleanup old audit log entries beyond retention period.
    pub async fn cleanup(&self, retention_days: i64) -> Result<u64> {
        let cutoff = chrono::Utc::now().timestamp() - (retention_days * 86400);

        let result = sqlx::query("DELETE FROM audit_log WHERE created < $1")
            .bind(cutoff)
            .execute(&self.pool)
            .await;

        match result {
            Ok(res) => {
                sweep_network_actors(&self.pool).await?;
                Ok(res.rows_affected())
            }
            Err(e) => {
                if e.to_string().contains("audit_log") {
                    debug!("audit_log table not found, skipping cleanup");
                    Ok(0)
                } else {
                    Err(e).context("failed to cleanup audit log")
                }
            }
        }
    }
}

impl std::fmt::Debug for AuditService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditService").finish()
    }
}

/// Who is acting in the request currently being handled, and from where.
#[derive(Debug, Clone, Default)]
pub struct AuditActor {
    /// The signed-in user (session or API token), `None` for a visitor.
    pub user_id: Option<Uuid>,
    /// The vetted client address (`ClientIp`).
    pub ip: String,
    /// The request's `User-Agent`.
    pub user_agent: String,
}

tokio::task_local! {
    /// Set for the length of a request by `middleware::scope_audit_actor`.
    static AUDIT_ACTOR: AuditActor;
}

impl AuditActor {
    /// The actor of the request being handled, or an empty one outside a
    /// request (and in a task spawned from one, which loses the scope).
    pub fn current() -> Self {
        AUDIT_ACTOR.try_with(Clone::clone).unwrap_or_default()
    }

    /// Run `fut` with `self` as the request's actor.
    pub async fn scope<F: std::future::Future>(self, fut: F) -> F::Output {
        AUDIT_ACTOR.scope(self, fut).await
    }
}

/// The one audit helper the write services call.
///
/// Cheap to clone. [`AuditTrail::disabled`] records nothing, for a service
/// built outside `AppState` (a test constructing one directly).
#[derive(Clone, Default)]
pub struct AuditTrail {
    inner: Option<Arc<AuditTrailInner>>,
}

struct AuditTrailInner {
    content: AuditService,
    security: SecurityAudit,
    /// The running site's enabled plugins, shared with `AppState`, so enabling
    /// or disabling `trovato_audit_log` is seen at the next write.
    enabled_plugins: Arc<RwLock<HashSet<String>>>,
}

impl AuditTrail {
    /// The trail for a running site.
    pub fn new(
        pool: PgPool,
        ip_storage: crate::client_addr::ClientIpStorage,
        enabled_plugins: Arc<RwLock<HashSet<String>>>,
    ) -> Self {
        Self {
            inner: Some(Arc::new(AuditTrailInner {
                content: AuditService::with_ip_storage(pool.clone(), ip_storage),
                security: SecurityAudit::with_ip_storage(pool, ip_storage),
                enabled_plugins,
            })),
        }
    }

    /// The trail for a process with no running site (the command line):
    /// which plugins are enabled is read from the database once.
    pub async fn offline(pool: PgPool) -> Self {
        let enabled = crate::plugin::status::get_enabled_names(&pool)
            .await
            .unwrap_or_default()
            .into_iter()
            .collect();
        Self::new(
            pool,
            crate::client_addr::ClientIpStorage::Full,
            Arc::new(RwLock::new(enabled)),
        )
    }

    /// A trail that records nothing.
    pub fn disabled() -> Self {
        Self::default()
    }

    /// Whether `site` keeps an audit log: a site that does not run the plugin
    /// stores no row of it (hosted tenancy part 10).
    pub(crate) fn content_enabled_on(&self, site: Uuid) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.enabled_plugins.read().contains(AUDIT_LOG_PLUGIN))
            && if site == crate::tenant_scope::write_tenant() {
                crate::plugin::site_plugins::active_here(AUDIT_LOG_PLUGIN)
            } else {
                crate::plugin::site_plugins::active_on(site, AUDIT_LOG_PLUGIN)
            }
    }

    /// Record one content audit row, when `trovato_audit_log` is enabled.
    ///
    /// `actor` is the account that acted when the caller knows (a service
    /// handed a `UserContext` passes `Actor::account_id`, `None` for the
    /// anonymous visitor); `None` takes the request's signed-in user. A failed
    /// write is logged and swallowed: the change it describes has happened.
    ///
    /// The row is of the site the request or job is on, the main site outside
    /// one.
    pub async fn record(
        &self,
        action: &str,
        entity_type: &str,
        entity_id: impl std::fmt::Display,
        actor: Option<Uuid>,
        details: serde_json::Value,
    ) {
        let site = crate::tenant_scope::write_tenant();
        self.record_on(site, action, entity_type, entity_id, actor, details)
            .await;
    }

    /// [`Self::record`] for a change made to `site`, wherever it was made
    /// from: the network's own screens and the command line act on a site from
    /// outside it, and the site shows what they did as a network
    /// administrator's.
    pub async fn record_on(
        &self,
        site: Uuid,
        action: &str,
        entity_type: &str,
        entity_id: impl std::fmt::Display,
        actor: Option<Uuid>,
        details: serde_json::Value,
    ) {
        let Some(inner) = &self.inner else { return };
        if !self.content_enabled_on(site) {
            return;
        }
        let request = AuditActor::current();
        let user_id = actor.or(request.user_id);
        let entity_id = entity_id.to_string();
        if let Err(e) = inner
            .content
            .log(
                site,
                action,
                entity_type,
                &entity_id,
                user_id,
                &request.ip,
                details,
            )
            .await
        {
            tracing::error!(
                error = %e,
                action,
                entity_type,
                entity_id = %entity_id,
                "audit log write failed"
            );
        }
    }

    /// Emit one security event, filling in the request's actor, address and
    /// `User-Agent` where the event does not already name them.
    ///
    /// Best effort, on the pool: for an event with no stored change behind
    /// it. An event that records a change is written with
    /// [`Self::security_in`].
    pub async fn security(&self, event: SecurityEvent) {
        let Some(inner) = &self.inner else { return };
        inner
            .security
            .emit(event.with_request_context(&AuditActor::current()))
            .await;
    }

    /// Write one security event on `conn`, inside the transaction that makes
    /// the change it records, filling in the request's actor, address and
    /// `User-Agent` as [`Self::security`] does. The change and its event
    /// commit together or not at all.
    ///
    /// # Errors
    ///
    /// When the insert fails. The caller must then fail its transaction: a
    /// change whose event cannot be written does not happen. A trail that
    /// records nothing ([`Self::disabled`]) writes nothing and succeeds.
    pub async fn security_in(
        &self,
        conn: &mut sqlx::PgConnection,
        event: SecurityEvent,
    ) -> anyhow::Result<()> {
        let Some(inner) = &self.inner else {
            return Ok(());
        };
        inner
            .security
            .record_in(conn, event.with_request_context(&AuditActor::current()))
            .await
    }

    /// [`Self::security_in`] without the request's context: the event is
    /// written exactly as the caller built it, for a caller that names every
    /// field its event carries (a route that writes the address it vetted
    /// and no `User-Agent`).
    ///
    /// # Errors
    ///
    /// As [`Self::security_in`].
    pub async fn security_as_built_in(
        &self,
        conn: &mut sqlx::PgConnection,
        event: SecurityEvent,
    ) -> anyhow::Result<()> {
        let Some(inner) = &self.inner else {
            return Ok(());
        };
        inner.security.record_in(conn, event).await
    }

    /// `event`, with the request's context as [`Self::security_in`] fills it
    /// in, as the row it is written as: for a change made in one statement
    /// that appends its event in the same statement. `None` for a trail that
    /// records nothing.
    pub(crate) fn event_row(&self, event: SecurityEvent) -> Option<crate::audit::EventRow> {
        let inner = self.inner.as_ref()?;
        Some(
            inner
                .security
                .row(&event.with_request_context(&AuditActor::current())),
        )
    }

    /// [`Self::security_in`] for each of `events`, in order.
    ///
    /// # Errors
    ///
    /// As [`Self::security_in`], at the first event that fails.
    pub async fn security_all_in(
        &self,
        conn: &mut sqlx::PgConnection,
        events: impl IntoIterator<Item = SecurityEvent>,
    ) -> anyhow::Result<()> {
        for event in events {
            self.security_in(conn, event).await?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for AuditTrail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditTrail")
            .field("enabled", &self.inner.is_some())
            .finish()
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    #[test]
    fn retention_cutoff_calculation() {
        let days = 90;
        let now = chrono::Utc::now().timestamp();
        let cutoff = now - (days * 86400);
        assert!(cutoff < now);
        assert_eq!(now - cutoff, days * 86400);
    }
}
