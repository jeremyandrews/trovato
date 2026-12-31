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
//! nobody ([`NETWORK_ADMINISTRATOR`]); who it was, and what the row leaves out,
//! is in `audit_network_actor`, which the operator alone reads.
//!
//! A writer that puts an account's name, address or IP in a row's details does
//! it under a key of `PERSON_KEYS`, or as `name` on a row about an account:
//! that key is all that keeps it from the site.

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
/// acted on it, on both its reports.
pub const NETWORK_ADMINISTRATOR: &str = "Network administrator";

/// The opening of a statement that writes an audit row of either kind
/// (`audit_log`, `tool_invocation`): `person`, one row that says whether the
/// `network` acted on a site, or a `stranger`. Its placeholders, bound by
/// [`bind_actor`]: `$1` the row's id, `$2` its site, `$3` the account that acted
/// and `$4` whether it acted from outside the site (the network's own screens,
/// the command line).
///
/// An account acts as the network when it is the main site's, or gone: nobody can
/// vouch for that one. An account of another site is a stranger here, a visitor
/// as any other, and is not named. Each site has its own `system` account, so
/// what the site does by itself is its own.
///
/// What the site's row keeps is chosen by this alone, between the whole row and
/// one made without knowing who acted ([`without_person`]): were a word
/// compared with the person's name, the row would answer whether it is the name.
macro_rules! acting {
    () => {
        "WITH person AS MATERIALIZED ( \
           SELECT a.on_site AND (a.outside OR (a.known \
                      AND COALESCE(u.tenant_id = '0193a5a0-0001-7000-8000-000000000001'::uuid, \
                                   true))) AS network, \
                  a.on_site AND NOT a.outside AND a.known \
                      AND COALESCE(u.tenant_id <> $2::uuid \
                          AND u.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'::uuid, \
                                   false) AS stranger \
           FROM (SELECT $2::uuid <> '0193a5a0-0001-7000-8000-000000000001'::uuid AS on_site, \
                        $4::bool AS outside, \
                        ($3::uuid IS NOT NULL \
                         AND $3::uuid <> '00000000-0000-0000-0000-000000000000'::uuid) AS known) a \
           LEFT JOIN users u ON a.on_site AND NOT a.outside AND u.id = $3::uuid) "
    };
}
pub(crate) use acting;

/// The keys of a row's details that hold an account's name, address or IP,
/// whatever the row is about. On a row about an account, `name` is one too.
const PERSON_KEYS: &[&str] = &[
    "mail",
    "email",
    "username",
    "user_name",
    "display_name",
    "ip",
    "ip_address",
    "user_agent",
];

/// Whether `text` holds the account id `person`. An id, unlike a name, cannot be
/// guessed, so leaving it out tells nobody anything.
fn holds_id(text: &str, person: Option<&str>) -> bool {
    person.is_some_and(|id| text.to_ascii_lowercase().contains(id))
}

/// `details` of a change to a `entity_type` as a site keeps them when the
/// network made it, `None` when nothing is left. What goes is decided by its key
/// ([`PERSON_KEYS`]) or by being the acting account's own id, never by being that
/// account's name.
///
/// `built_here` is a row of the network's own screens or the command line, whose
/// details the kernel makes and puts no person in: only the id is looked for.
fn without_person(
    details: &serde_json::Value,
    entity_type: &str,
    person: Option<&str>,
    built_here: bool,
) -> Option<serde_json::Value> {
    use serde_json::Value;
    let below = |value: &Value| without_person(value, entity_type, person, built_here);
    match details {
        Value::String(text) => (!holds_id(text, person)).then(|| details.clone()),
        Value::Array(values) => Some(values.iter().filter_map(below).collect()),
        Value::Object(map) => Some(Value::Object(
            map.iter()
                .filter(|(key, _)| {
                    let names = PERSON_KEYS.contains(&key.as_str())
                        || (entity_type == "user" && *key == "name");
                    !(holds_id(key, person) || (names && !built_here))
                })
                .filter_map(|(key, value)| Some((key.clone(), below(value)?)))
                .collect(),
        )),
        _ => Some(details.clone()),
    }
}

/// One statement being bound.
type Statement<'q> = sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>;

/// Bind the four placeholders of [`acting!`], in its order.
pub(crate) fn bind_actor<'q>(
    sql: &'static str,
    row: Uuid,
    site: Uuid,
    user: Option<Uuid>,
) -> Statement<'q> {
    sqlx::query(sql)
        .bind(row)
        .bind(site)
        .bind(user)
        .bind(from_outside(site))
}

/// Whether what is being done to `site` is done from outside it: on the network's
/// own screens or by the command line.
fn from_outside(site: Uuid) -> bool {
    site != crate::tenant_scope::write_tenant()
}

/// A content audit row to write.
pub(crate) struct NewRow<'a> {
    /// The site it is of.
    pub site: Uuid,
    pub action: &'a str,
    pub entity_type: &'a str,
    pub entity_id: &'a str,
    pub user_id: Option<Uuid>,
    /// What of the client address is stored.
    pub ip_address: &'a str,
    pub details: &'a serde_json::Value,
}

/// Write one row of `audit_log`, in one statement, on whatever `executor` is.
pub(crate) async fn insert<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    row: NewRow<'_>,
) -> sqlx::Result<()> {
    // Which of the two the site keeps is the statement's to say, for it alone
    // knows whose the account is. On the main site nobody is left out.
    let person = row.user_id.map(|id| id.to_string());
    let (entity_id, details) = if row.site == crate::models::tenant::DEFAULT_TENANT_ID {
        ("", None)
    } else {
        (
            if holds_id(row.entity_id, person.as_deref()) {
                ""
            } else {
                row.entity_id
            },
            without_person(
                row.details,
                row.entity_type,
                person.as_deref(),
                from_outside(row.site),
            ),
        )
    };
    // A v7 id, so rows written in the same second still read back in the
    // order they were written.
    bind_actor(
        concat!(
            acting!(),
            ", actor AS (INSERT INTO audit_network_actor \
                 (row_id, tenant_id, user_id, ip_address, entity_id, details) \
               SELECT $1, $2, $3, $5, $8, $9 FROM person WHERE network) \
             INSERT INTO audit_log (id, tenant_id, by_network, action, entity_type, entity_id, \
                                    user_id, ip_address, details, created) \
             SELECT $1, $2, network, $6, $7, \
                    CASE WHEN network THEN $10 ELSE $8 END, \
                    CASE WHEN NOT network AND NOT stranger THEN $3 END, \
                    CASE WHEN network THEN '' ELSE $5 END, \
                    CASE WHEN network THEN $11 ELSE $9 END, \
                    EXTRACT(EPOCH FROM NOW())::bigint \
             FROM person"
        ),
        Uuid::now_v7(),
        row.site,
        row.user_id,
    )
    .bind(row.ip_address)
    .bind(row.action)
    .bind(row.entity_type)
    .bind(row.entity_id)
    .bind(row.details)
    .bind(entity_id)
    .bind(details.unwrap_or_else(|| serde_json::json!({})))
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
    /// which plugins are enabled, and on which sites, is read from the database
    /// once. When that cannot be read, no content row is written: which site
    /// keeps an audit log is not known.
    pub async fn offline(pool: PgPool) -> Self {
        let enabled = async {
            crate::plugin::site_plugins::load_once(&pool).await?;
            crate::plugin::status::get_enabled_names(&pool).await
        }
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(
                error = format!("{e:#}"),
                "the audit log records nothing: which sites run it could not be read"
            );
            Vec::new()
        })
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
    use super::*;
    use serde_json::json;

    /// What a site keeps goes by keys and by the account's id, at any depth, and
    /// a word that may be somebody's name stays where it is no account's.
    #[test]
    fn what_a_site_keeps_goes_by_key_and_id() {
        let id = "0193a5a0-aaaa-7000-8000-000000000001";
        let details = json!({
            "title": "About jane",
            "name": "jane",
            "mail": "jane@example.test",
            "from": { "ip": "192.0.2.1", "path": format!("/user/{id}") },
            "by": id.to_uppercase(),
            "changed": ["name", id],
            "count": 3,
        });
        assert_eq!(
            without_person(&details, "item", Some(id), false),
            Some(json!({
                "title": "About jane", "name": "jane", "from": {},
                "changed": ["name"], "count": 3,
            }))
        );
        assert_eq!(
            without_person(&json!({ "name": "jane", "status": 1 }), "user", None, false),
            Some(json!({ "status": 1 }))
        );
        // The kernel's own words, from the network's screens.
        assert_eq!(
            without_person(
                &json!({ "name": "editor", "by": id }),
                "role",
                Some(id),
                true
            ),
            Some(json!({ "name": "editor" }))
        );
    }

    #[test]
    fn retention_cutoff_calculation() {
        let days = 90;
        let now = chrono::Utc::now().timestamp();
        let cutoff = now - (days * 86400);
        assert!(cutoff < now);
        assert_eq!(now - cutoff, days * 86400);
    }
}
