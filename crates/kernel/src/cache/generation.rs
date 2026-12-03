//! Cache generations: how one server tells the others to drop a cache.
//!
//! Each in-process cache that holds data from Postgres is a [`CacheKind`]. A
//! write clears its own server's cache at once and then calls [`bump`], which
//! adds one to that kind's counter in the Redis hash `cache:gen`. Every server
//! (one or many) polls the hash every 250 ms and clears a kind whose counter
//! differs from the value it last saw.
//!
//! Counters alone miss a Redis that went backwards: restarted without
//! persistence, failed over to a replica that lagged, or lost the hash. A few
//! bumps later a counter can be back at exactly the value a server saw, and
//! that server would keep what it has. So each poll also reads the hash's
//! epoch (a random number in the field `_epoch`, written with `HSETNX` when it
//! is missing, in the same transaction as the read) and Redis's `run_id`
//! (`INFO server`), which every Redis process has its own of. A different
//! epoch or run id than last time clears every kind (B405).
//!
//! A bump that fails, Redis being unreachable, is owed: the writing server
//! remembers the kind and its poller sends the bump before its next successful
//! read. `verification/tla/CacheGenerations.tla` models all of this, and
//! `docs/design/cache-invalidation.md` states the bound it gives.
//!
//! No messages, no payload, no origin: a bump clears the whole kind, including
//! on the server that wrote. When Redis cannot be reached the poller logs once
//! and keeps trying, and the caches' own TTLs bound how stale they get.

use crate::redis_conn::BoundedRedis;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use redis::AsyncCommands;
use tracing::{info, warn};

/// The Redis hash holding one counter per kind.
const GENERATION_KEY: &str = "cache:gen";

/// The field of the hash holding its epoch. Not a kind's name: those have no
/// leading underscore.
const EPOCH_FIELD: &str = "_epoch";

/// How often each server reads the counters.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// How long a process that bumped waits before it says the servers have
/// cleared: four polls, so a server whose poll runs a little late under load
/// has still read the new counters. A bound, not a handshake: a server whose
/// poller is stalled (Redis unreachable from it) still falls back to its TTLs.
pub const SETTLE: Duration = POLL_INTERVAL.saturating_mul(4);

/// The generations this process bumps, set once when the server's state is
/// built.
static GLOBAL: OnceLock<Arc<Generations>> = OnceLock::new();

/// One in-process cache another server's write can make stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CacheKind {
    /// Each user's permissions and role names (`PermissionService`).
    Permissions,
    /// Loaded user records (`UserService`).
    Users,
    /// Loaded items (`ItemService`).
    Items,
    /// `tap_field_access` answers (`ItemService`).
    FieldAccess,
    /// Content type definitions (`ContentTypeRegistry`).
    ContentTypes,
    /// Categories and their tag lists (`CategoryService`).
    Categories,
    /// Gather query definitions and distinct values (`GatherService`).
    Gather,
    /// Redirect lookups (`RedirectCache`).
    Redirects,
    /// Interface string translations (`LocaleService`).
    Locale,
    /// Config menus by stage and language (`menu::navigation`).
    Menus,
    /// Stored text formats (`content::text_format`).
    TextFormats,
    /// The default and admin themes (`theme::registry`).
    Themes,
    /// Site configuration values held in memory: the front page path
    /// (`routes::front`).
    SiteConfig,
    /// The site's languages and the default language prefix
    /// (`AppState::languages`).
    Languages,
    /// The hostname-to-tenant map host-mode resolution reads
    /// (`middleware::tenant`), built from `tenant_domain`.
    TenantDomains,
    /// Group types (`group::GroupRules`, B298a).
    GroupTypes,
}

impl CacheKind {
    /// Every kind, for a writer that may have touched any of them.
    pub const ALL: [CacheKind; 16] = [
        CacheKind::Permissions,
        CacheKind::Users,
        CacheKind::Items,
        CacheKind::FieldAccess,
        CacheKind::ContentTypes,
        CacheKind::Categories,
        CacheKind::Gather,
        CacheKind::Redirects,
        CacheKind::Locale,
        CacheKind::Menus,
        CacheKind::TextFormats,
        CacheKind::Themes,
        CacheKind::SiteConfig,
        CacheKind::Languages,
        CacheKind::TenantDomains,
        CacheKind::GroupTypes,
    ];

    /// The field name in the Redis hash.
    pub fn as_str(self) -> &'static str {
        match self {
            CacheKind::Permissions => "permissions",
            CacheKind::Users => "users",
            CacheKind::Items => "items",
            CacheKind::FieldAccess => "field_access",
            CacheKind::ContentTypes => "content_types",
            CacheKind::Categories => "categories",
            CacheKind::Gather => "gather",
            CacheKind::Redirects => "redirects",
            CacheKind::Locale => "locale",
            CacheKind::Menus => "menus",
            CacheKind::TextFormats => "text_formats",
            CacheKind::Themes => "themes",
            CacheKind::SiteConfig => "site_config",
            CacheKind::Languages => "languages",
            CacheKind::TenantDomains => "tenant_domains",
            CacheKind::GroupTypes => "group_types",
        }
    }

    /// The kind named `name`, as [`as_str`](Self::as_str) spells it: how an
    /// operator names one (`trovato cache clear --kind items`).
    pub fn from_name(name: &str) -> Option<CacheKind> {
        Self::ALL.into_iter().find(|k| k.as_str() == name)
    }

    /// The kind whose cache holds rows of `table`, if any.
    pub fn for_table(table: &str) -> Option<CacheKind> {
        let table = table.trim_matches('"').rsplit('.').next().unwrap_or(table);
        Some(match table {
            "users" => CacheKind::Users,
            "roles" | "role_permissions" | "user_roles" => CacheKind::Permissions,
            "item" | "item_revision" | "item_translation" => CacheKind::Items,
            "item_type" => CacheKind::ContentTypes,
            "category" | "category_tag" | "category_tag_hierarchy" => CacheKind::Categories,
            "gather_query" => CacheKind::Gather,
            "redirect" => CacheKind::Redirects,
            "locale_string" => CacheKind::Locale,
            "menu_link" | "url_alias" => CacheKind::Menus,
            "text_format" => CacheKind::TextFormats,
            "site_config" => CacheKind::SiteConfig,
            "language" => CacheKind::Languages,
            "tenant_domain" => CacheKind::TenantDomains,
            "group_type" => CacheKind::GroupTypes,
            _ => return None,
        })
    }
}

/// Use `redis` for bumps from this process. The first call wins; a test
/// process that builds several states keeps the first one's Redis.
pub fn init(redis: &redis::Client) {
    let _ = GLOBAL.set(Generations::new(redis.clone(), GENERATION_KEY));
}

/// Tell every server, this one included, to clear `kind`.
///
/// Call it after the write has committed. It does not wait: the increment is
/// sent from a background task, so it may be called from synchronous code. A
/// bump that cannot reach Redis is owed and sent by this server's poller once
/// Redis answers. A process that never called [`init`] (a unit test) bumps
/// nothing.
pub fn bump(kind: CacheKind) {
    bump_all(&[kind]);
}

/// [`bump`] for several kinds at once.
pub fn bump_all(kinds: &[CacheKind]) {
    if let Some(generations) = GLOBAL.get() {
        generations.bump_all(kinds);
    }
}

/// Bump `kinds` and wait for Redis to answer: for a command line process,
/// which exits as soon as it is done, and so reports a failure rather than
/// owing the bump.
pub async fn bump_now(redis: &redis::Client, kinds: &[CacheKind]) -> anyhow::Result<()> {
    increment(redis, GENERATION_KEY, kinds).await
}

/// `kind`'s current counter, for a caller that wants a cheap stand-in for "has
/// anything of this kind changed" without reading the rows themselves — a
/// feed's `ETag` folds in the categories counter rather than re-querying every
/// tag's label on every poll. `None` when Redis cannot be reached or the
/// counter has never been bumped; a caller that cannot tell those apart from
/// "unchanged" is already relying on `changed` timestamps for its exactness.
pub async fn current(redis: &redis::Client, kind: CacheKind) -> Option<i64> {
    let mut conn = redis.bounded_connection().await.ok()?;
    conn.hget(GENERATION_KEY, kind.as_str()).await.ok()
}

async fn increment(redis: &redis::Client, key: &str, kinds: &[CacheKind]) -> anyhow::Result<()> {
    let mut conn = redis.bounded_connection().await?;
    let mut pipe = redis::pipe();
    pipe.atomic();
    for kind in kinds {
        pipe.hincr(key, kind.as_str(), 1).ignore();
    }
    pipe.query_async::<()>(&mut conn).await?;
    Ok(())
}

/// Poll the counters forever, calling `clear` for each kind that changed, and
/// for every kind when Redis restarted, failed over or lost the hash.
///
/// The first successful read only records what it saw. A watcher on the Redis
/// [`init`] was given also sends the bumps this process owes.
pub fn spawn_watcher<F, Fut>(redis: redis::Client, clear: F)
where
    F: Fn(CacheKind) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send,
{
    match GLOBAL.get() {
        Some(global) if same_redis(&global.redis, &redis) => global.spawn_watcher(clear),
        _ => Generations::new(redis, GENERATION_KEY).spawn_watcher(clear),
    }
}

/// Whether `a` and `b` reach the same Redis database.
fn same_redis(a: &redis::Client, b: &redis::Client) -> bool {
    let (a, b) = (a.get_connection_info(), b.get_connection_info());
    a.addr == b.addr && a.redis.db == b.redis.db
}

/// One generations hash and the bumps this process owes it. The process's
/// own is `cache:gen` on the site's Redis, behind [`init`], [`bump`] and
/// [`spawn_watcher`]; a test makes one of its own to run two servers in one
/// process.
pub struct Generations {
    redis: redis::Client,
    key: String,
    /// Kinds a bump from this process failed to reach Redis for.
    owed: Mutex<HashSet<CacheKind>>,
}

/// What one poll read.
struct Snapshot {
    /// Redis's `run_id`, or `None` when this Redis refuses `INFO`.
    run_id: Option<String>,
    epoch: Option<i64>,
    counters: HashMap<String, i64>,
}

impl Generations {
    /// The generations in the hash `key` on `redis`.
    pub fn new(redis: redis::Client, key: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            redis,
            key: key.into(),
            owed: Mutex::new(HashSet::new()),
        })
    }

    /// [`bump_all`](crate::cache::generation::bump_all) against this hash.
    pub fn bump(self: &Arc<Self>, kind: CacheKind) {
        self.bump_all(&[kind]);
    }

    /// [`bump_all`](crate::cache::generation::bump_all) against this hash:
    /// sent from a background task, owed when it fails.
    pub fn bump_all(self: &Arc<Self>, kinds: &[CacheKind]) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            // No runtime to send it from: owe it, for a poller to send.
            self.owe(kinds);
            return;
        };
        let this = Arc::clone(self);
        let kinds = kinds.to_vec();
        handle.spawn(async move {
            if let Err(e) = increment(&this.redis, &this.key, &kinds).await {
                this.owe(&kinds);
                warn!(
                    error = %e,
                    "failed to bump cache generations; this server sends the bump when Redis \
                     answers again, and other servers rely on their TTLs until then"
                );
            }
        });
    }

    /// Whether this process owes a bump of `kind`: one failed and no poll has
    /// sent it since.
    pub fn owes(&self, kind: CacheKind) -> bool {
        self.owed_set().contains(&kind)
    }

    fn owed_set(&self) -> std::sync::MutexGuard<'_, HashSet<CacheKind>> {
        self.owed.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn owe(&self, kinds: &[CacheKind]) {
        self.owed_set().extend(kinds.iter().copied());
    }

    /// [`spawn_watcher`](crate::cache::generation::spawn_watcher) on this hash.
    pub fn spawn_watcher<F, Fut>(self: &Arc<Self>, clear: F)
    where
        F: Fn(CacheKind) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let mut seen: Option<Snapshot> = None;
            let mut conn = None;
            let mut failing = false;
            let mut warned_no_run_id = false;
            let mut tick = tokio::time::interval(POLL_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let read = match conn.as_mut() {
                    Some(c) => this.poll(c).await,
                    None => match this.redis.bounded_connection().await {
                        Ok(mut c) => {
                            let r = this.poll(&mut c).await;
                            conn = Some(c);
                            r
                        }
                        Err(e) => Err(e),
                    },
                };
                let current = match read {
                    Ok(current) => current,
                    Err(e) => {
                        conn = None;
                        if !failing {
                            warn!(error = %e, "cannot read cache generations; caches fall back to their TTLs");
                            failing = true;
                        }
                        continue;
                    }
                };
                if failing {
                    info!("cache generations readable again");
                    failing = false;
                }
                if current.run_id.is_none() && !warned_no_run_id {
                    warn!(
                        "Redis refuses INFO, so a failover to a replica that lagged is not \
                         noticed; caches may serve what such a failover lost until their TTLs"
                    );
                    warned_no_run_id = true;
                }
                if let Some(previous) = &seen {
                    let reset =
                        current.epoch != previous.epoch || current.run_id != previous.run_id;
                    if reset {
                        info!(
                            "Redis restarted, failed over or lost the cache generations; \
                             clearing every cache"
                        );
                    }
                    for kind in CacheKind::ALL {
                        if reset
                            || current.counters.get(kind.as_str())
                                != previous.counters.get(kind.as_str())
                        {
                            clear(kind).await;
                        }
                    }
                }
                seen = Some(current);
            }
        });
    }

    /// One poll: send what this process owes, then read the run id, and set
    /// the epoch if it is missing and read the hash in one transaction.
    async fn poll(
        &self,
        conn: &mut redis::aio::MultiplexedConnection,
    ) -> redis::RedisResult<Snapshot> {
        let owed: Vec<CacheKind> = std::mem::take(&mut *self.owed_set()).into_iter().collect();
        if !owed.is_empty() {
            let mut pipe = redis::pipe();
            pipe.atomic();
            for kind in &owed {
                pipe.hincr(&self.key, kind.as_str(), 1).ignore();
            }
            if let Err(e) = pipe.query_async::<()>(conn).await {
                self.owe(&owed);
                return Err(e);
            }
            info!(
                kinds = ?owed.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
                "sent the cache generation bumps owed since Redis was unreachable"
            );
        }

        let run_id = match redis::cmd("INFO")
            .arg("server")
            .query_async::<String>(conn)
            .await
        {
            Ok(info) => parse_run_id(&info),
            Err(e)
                if e.is_io_error()
                    || e.is_timeout()
                    || e.is_connection_dropped()
                    || e.is_connection_refusal() =>
            {
                return Err(e);
            }
            // Refused (an ACL, a managed Redis): go on without it.
            Err(_) => None,
        };

        // Positive and never zero.
        let fresh_epoch = (rand::random::<i64>() & i64::MAX) | 1;
        let (counters,): (HashMap<String, i64>,) = redis::pipe()
            .atomic()
            .hset_nx(&self.key, EPOCH_FIELD, fresh_epoch)
            .ignore()
            .hgetall(&self.key)
            .query_async(conn)
            .await?;
        Ok(Snapshot {
            run_id,
            epoch: counters.get(EPOCH_FIELD).copied(),
            counters,
        })
    }
}

/// The `run_id:` line of `INFO server`.
fn parse_run_id(info: &str) -> Option<String> {
    info.lines()
        .find_map(|line| line.trim().strip_prefix("run_id:"))
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_its_own_field() {
        let names: std::collections::HashSet<_> =
            CacheKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(names.len(), CacheKind::ALL.len());
    }

    #[test]
    fn every_kind_is_found_by_its_name() {
        for kind in CacheKind::ALL {
            assert_eq!(CacheKind::from_name(kind.as_str()), Some(kind));
        }
        assert_eq!(CacheKind::from_name("Items"), None);
        assert_eq!(CacheKind::from_name(""), None);
    }

    #[test]
    fn the_epoch_field_is_no_kinds_name() {
        assert_eq!(CacheKind::from_name(EPOCH_FIELD), None);
    }

    #[test]
    fn the_run_id_is_read_from_info_server() {
        let info = "# Server\r\nredis_version:7.2.4\r\nrun_id:5d1c0e6f2a\r\ntcp_port:6379\r\n";
        assert_eq!(parse_run_id(info).as_deref(), Some("5d1c0e6f2a"));
        assert_eq!(parse_run_id("# Server\r\nredis_version:7.2.4\r\n"), None);
        assert_eq!(parse_run_id("run_id:\r\n"), None);
    }

    #[test]
    fn tables_map_to_their_cache() {
        assert_eq!(CacheKind::for_table("item"), Some(CacheKind::Items));
        assert_eq!(
            CacheKind::for_table("public.redirect"),
            Some(CacheKind::Redirects)
        );
        assert_eq!(
            CacheKind::for_table("\"locale_string\""),
            Some(CacheKind::Locale)
        );
        assert_eq!(CacheKind::for_table("comment"), None);
    }
}
