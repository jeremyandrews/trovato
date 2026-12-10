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
//! is missing) and which Redis answered: its `run_id` (`INFO server`, new on
//! every restart) and its `master_replid` (`INFO replication`, new on every
//! promotion, a failback to an earlier primary included). A different epoch,
//! run id or replication id than last time clears every kind (B405). One poll
//! is one round trip and one transaction.
//!
//! A bump that fails, Redis being unreachable, is owed: the writing server
//! remembers the kind and its poller sends the bump with its next successful
//! read. A server's watcher starts from a baseline read before the server
//! fills any cache; without one, its first read clears every kind. A clear
//! whose reload from Postgres failed is tried again on every poll until it
//! takes. `verification/tla/CacheGenerations.tla` models all of this, and
//! `docs/design/cache-invalidation.md` states the bound it gives.
//!
//! A plugin's write through the `db` host functions clears its own server at
//! once too: [`clear_then_bump`] runs the clear registered with
//! [`set_local_clear`] (awaited, so the plugin's next read sees the new row)
//! and then bumps, as a kernel write does. Until startup registers that clear, a
//! plugin write only bumps, and the watcher clears this server on its next poll.
//!
//! No messages, no payload, no origin: a bump clears the whole kind, including
//! on the server that wrote. When Redis cannot be reached the poller logs once
//! and keeps trying, and the caches' own TTLs bound how stale they get (for
//! content types and gather queries, whose entries never expire, their periodic
//! reload does).

use crate::redis_conn::BoundedRedis;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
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

/// A poll interval a test sets, in milliseconds, before it builds a state; 0
/// means [`POLL_INTERVAL`]. Lets a test keep the watcher from clearing while
/// it asserts that a write cleared its own server without it.
static POLL_OVERRIDE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Make watchers started after this call poll every `interval`. For tests.
#[doc(hidden)]
pub fn set_poll_interval_for_tests(interval: Duration) {
    let ms = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX);
    POLL_OVERRIDE_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

fn poll_interval() -> Duration {
    match POLL_OVERRIDE_MS.load(std::sync::atomic::Ordering::Relaxed) {
        0 => POLL_INTERVAL,
        ms => Duration::from_millis(ms),
    }
}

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
    /// Stored lens configurations (`display::store`, B478c).
    Lenses,
    /// Vote kinds (`votes::kinds`, B294a).
    VoteKinds,
    /// Plugin blog policies and which blogs enabled which plugins
    /// (`plugin::blog_plugins`, hosted tenancy part 10).
    BlogPlugins,
}

impl CacheKind {
    /// Every kind, for a writer that may have touched any of them.
    pub const ALL: [CacheKind; 19] = [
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
        CacheKind::Lenses,
        CacheKind::VoteKinds,
        CacheKind::BlogPlugins,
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
            CacheKind::Lenses => "lenses",
            CacheKind::VoteKinds => "vote_kinds",
            CacheKind::BlogPlugins => "blog_plugins",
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
            "roles" | "role_permissions" | "user_roles" | "user_tenant_role" => {
                CacheKind::Permissions
            }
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
            "lens_config" => CacheKind::Lenses,
            "vote_kind" => CacheKind::VoteKinds,
            "plugin_blog_policy" | "plugin_tenant" => CacheKind::BlogPlugins,
            _ => return None,
        })
    }
}

/// Use `redis` for bumps from this process. The first call wins; a test
/// process that builds several states keeps the first one's Redis.
pub fn init(redis: &redis::Client) {
    let _ = GLOBAL.set(Generations::new(redis.clone(), GENERATION_KEY));
}

/// How this server clears its own cache of one kind, as the watcher does.
type LocalClear =
    Arc<dyn Fn(CacheKind) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// The clear a write on this server runs before it bumps. Set by the server's
/// state; the last state built in a process wins.
static LOCAL_CLEAR: RwLock<Option<LocalClear>> = RwLock::new(None);

/// Register `clear` as how a write on this server drops its own cache of a
/// kind (the same callback the watcher uses).
pub fn set_local_clear<F, Fut, O>(clear: F)
where
    F: Fn(CacheKind) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = O> + Send + 'static,
    O: ClearOutcome + 'static,
{
    let hook: LocalClear = Arc::new(move |kind| {
        let fut = clear(kind);
        Box::pin(async move { fut.await.cleared() })
    });
    *LOCAL_CLEAR.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

/// Clear this server's cache of each of `kinds` and wait for it, then bump
/// them for every server. For a write that has committed and has no handle on
/// the kernel's services (a plugin's, through the `db` host functions): the
/// plugin's next read on this server sees the new rows. A clear that could not
/// reload is logged by the clear itself and left to the watcher's retry; it
/// never fails the write.
pub async fn clear_then_bump(kinds: &[CacheKind]) {
    let hook = LOCAL_CLEAR
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    clear_then(hook, kinds, bump_all).await;
}

async fn clear_then(
    hook: Option<LocalClear>,
    kinds: &[CacheKind],
    bump: impl FnOnce(&[CacheKind]),
) {
    if let Some(hook) = hook {
        for (i, kind) in kinds.iter().copied().enumerate() {
            if !kinds[..i].contains(&kind) {
                hook(kind).await;
            }
        }
    }
    bump(kinds);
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
    record(kinds);
    if let Some(generations) = GLOBAL.get() {
        generations.bump_all(kinds);
    }
}

tokio::task_local! {
    /// The bumps the task under [`record_bumps`] asked for, in order.
    static RECORDED: Arc<Mutex<Vec<CacheKind>>>;
}

/// Note `kinds` for a [`record_bumps`] the current task runs under.
fn record(kinds: &[CacheKind]) {
    let _ = RECORDED.try_with(|recorded| {
        recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(kinds);
    });
}

/// Run `work` and return, with its output, every bump it asked for from its
/// own task ([`bump`], [`bump_all`], [`clear_then_bump`], [`bump_now`]), in
/// order. A bump from a task `work` spawned is not seen. For tests: the
/// counters in Redis are shared by every writer in the process (and every
/// server), so they cannot say what one piece of work bumped.
#[doc(hidden)]
pub async fn record_bumps<F: Future>(work: F) -> (F::Output, Vec<CacheKind>) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let output = RECORDED.scope(Arc::clone(&recorded), work).await;
    let bumps = recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    (output, bumps)
}

/// Bump `kinds` and wait for Redis to answer: for a command line process,
/// which exits as soon as it is done, and so reports a failure rather than
/// owing the bump.
pub async fn bump_now(redis: &redis::Client, kinds: &[CacheKind]) -> anyhow::Result<()> {
    record(kinds);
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

/// What a clear callback says: `()` or `true` when the cache was cleared,
/// `false` when it could not be (a reload from Postgres failed and the old
/// entries are still served). A kind that was not cleared is tried again on
/// every poll until it is, whether or not the counters change again.
pub trait ClearOutcome {
    /// Whether the clear took effect.
    fn cleared(self) -> bool;
}

impl ClearOutcome for () {
    fn cleared(self) -> bool {
        true
    }
}

impl ClearOutcome for bool {
    fn cleared(self) -> bool {
        self
    }
}

/// What the generations on one Redis were when a server started, for its
/// watcher to compare its first read with.
pub struct Baseline(Snapshot);

/// Read the generations on `redis` once, before the server first fills any
/// cache, and hand the result to [`spawn_watcher_from`]. `None` when Redis
/// cannot be read; the watcher then clears every kind on its first successful
/// read, since a write may have landed between the caches filling and that
/// read.
pub async fn take_baseline(redis: &redis::Client) -> Option<Baseline> {
    Generations::new(redis.clone(), GENERATION_KEY)
        .read_once()
        .await
        .map(Baseline)
}

/// Poll the counters forever, calling `clear` for each kind that changed, and
/// for every kind when Redis restarted, failed over or lost the hash. With no
/// baseline, the first successful read clears every kind.
///
/// A watcher on the Redis [`init`] was given also sends the bumps this
/// process owes.
pub fn spawn_watcher<F, Fut, O>(redis: redis::Client, clear: F)
where
    F: Fn(CacheKind) -> Fut + Send + 'static,
    Fut: Future<Output = O> + Send,
    O: ClearOutcome,
{
    spawn_watcher_from(redis, None, clear);
}

/// [`spawn_watcher`], starting from what [`take_baseline`] read.
pub fn spawn_watcher_from<F, Fut, O>(redis: redis::Client, baseline: Option<Baseline>, clear: F)
where
    F: Fn(CacheKind) -> Fut + Send + 'static,
    Fut: Future<Output = O> + Send,
    O: ClearOutcome,
{
    let seen = baseline.map(|Baseline(snapshot)| snapshot);
    match GLOBAL.get() {
        Some(global) if same_redis(&global.redis, &redis) => global.watch(seen, clear),
        _ => Generations::new(redis, GENERATION_KEY).watch(seen, clear),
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
    /// What [`Self::take_baseline`] read, for the first watcher to start from.
    baseline: Mutex<Option<Snapshot>>,
}

/// Which Redis process answered, in which role. `run_id` changes when Redis
/// restarts; `master_replid` changes whenever a server is promoted to
/// primary, including a failback to a process that was primary before and so
/// still has its old `run_id`. `None` when this Redis refuses `INFO`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Identity {
    run_id: Option<String>,
    replid: Option<String>,
}

/// What one poll read.
struct Snapshot {
    identity: Option<Identity>,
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
            baseline: Mutex::new(None),
        })
    }

    /// [`bump_all`] against this hash.
    pub fn bump(self: &Arc<Self>, kind: CacheKind) {
        self.bump_all(&[kind]);
    }

    /// [`bump_all`] against this hash:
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

    /// [`take_baseline`] for this hash, kept for the next
    /// [`Self::spawn_watcher`].
    pub async fn take_baseline(&self) {
        let read = self.read_once().await;
        *self.baseline.lock().unwrap_or_else(|e| e.into_inner()) = read;
    }

    /// One read on a connection of its own; `None`, with a warning, when it
    /// fails.
    async fn read_once(&self) -> Option<Snapshot> {
        let read = match self.redis.bounded_connection().await {
            Ok(mut conn) => self.poll_with_fallback(&mut conn, &mut true).await,
            Err(e) => Err(e),
        };
        match read {
            Ok(snapshot) => Some(snapshot),
            Err(e) => {
                warn!(
                    error = %e,
                    "cannot read cache generations at startup; every cache is cleared once \
                     they can be read"
                );
                None
            }
        }
    }

    /// [`spawn_watcher`] on this hash, from the baseline
    /// [`Self::take_baseline`] kept, if any.
    pub fn spawn_watcher<F, Fut, O>(self: &Arc<Self>, clear: F)
    where
        F: Fn(CacheKind) -> Fut + Send + 'static,
        Fut: Future<Output = O> + Send,
        O: ClearOutcome,
    {
        let baseline = self
            .baseline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.watch(baseline, clear);
    }

    fn watch<F, Fut, O>(self: &Arc<Self>, baseline: Option<Snapshot>, clear: F)
    where
        F: Fn(CacheKind) -> Fut + Send + 'static,
        Fut: Future<Output = O> + Send,
        O: ClearOutcome,
    {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let mut seen: Option<Snapshot> = baseline;
            // Kinds whose last clear did not take effect.
            let mut uncleared: HashSet<CacheKind> = HashSet::new();
            let mut conn = None;
            let mut failing = false;
            let mut ask_info = true;
            let mut warned_no_info = false;
            let mut tick = tokio::time::interval(poll_interval());
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                // A clear that failed is tried again on every poll, Redis or
                // not: the change it was for is already in the past.
                for kind in std::mem::take(&mut uncleared) {
                    if !clear(kind).await.cleared() {
                        uncleared.insert(kind);
                    }
                }
                let read = match conn.as_mut() {
                    Some(c) => this.poll_with_fallback(c, &mut ask_info).await,
                    None => match this.redis.bounded_connection().await {
                        Ok(mut c) => {
                            let r = this.poll_with_fallback(&mut c, &mut ask_info).await;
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
                if current.identity.is_none() && !warned_no_info {
                    warn!(
                        "Redis refuses INFO, so a failover to a replica that lagged is not \
                         noticed; caches may serve what such a failover lost until their TTLs. \
                         Allow INFO for this Redis user."
                    );
                    warned_no_info = true;
                }
                let reset = match &seen {
                    None => {
                        info!(
                            "first read of the cache generations without a baseline; clearing \
                             every cache"
                        );
                        true
                    }
                    Some(previous) => {
                        let reset = current.epoch != previous.epoch
                            || current.identity != previous.identity;
                        if reset {
                            info!(
                                "Redis restarted, failed over or lost the cache generations; \
                                 clearing every cache"
                            );
                        }
                        reset
                    }
                };
                for kind in CacheKind::ALL {
                    let changed = reset
                        || seen.as_ref().is_some_and(|previous| {
                            current.counters.get(kind.as_str())
                                != previous.counters.get(kind.as_str())
                        });
                    if changed && !clear(kind).await.cleared() {
                        uncleared.insert(kind);
                    }
                }
                seen = Some(current);
            }
        });
    }

    /// [`Self::poll`], and once more without `INFO` if Redis refused the
    /// first attempt with a command error (an ACL, a managed Redis that
    /// blocks it). `ask_info` remembers that for later polls.
    async fn poll_with_fallback(
        &self,
        conn: &mut redis::aio::MultiplexedConnection,
        ask_info: &mut bool,
    ) -> redis::RedisResult<Snapshot> {
        match self.poll(conn, *ask_info).await {
            Err(e)
                if *ask_info
                    && !(e.is_io_error()
                        || e.is_timeout()
                        || e.is_connection_dropped()
                        || e.is_connection_refusal()) =>
            {
                *ask_info = false;
                self.poll(conn, false).await
            }
            other => other,
        }
    }

    /// One poll, in one round trip and one transaction: send what this
    /// process owes, read which Redis process answers and in which role, set
    /// the epoch if it is missing, and read the hash.
    async fn poll(
        &self,
        conn: &mut redis::aio::MultiplexedConnection,
        with_info: bool,
    ) -> redis::RedisResult<Snapshot> {
        let owed: Vec<CacheKind> = std::mem::take(&mut *self.owed_set()).into_iter().collect();
        // Positive and never zero.
        let fresh_epoch = (rand::random::<i64>() & i64::MAX) | 1;
        let mut pipe = redis::pipe();
        pipe.atomic();
        for kind in &owed {
            pipe.hincr(&self.key, kind.as_str(), 1).ignore();
        }
        if with_info {
            pipe.cmd("INFO").arg("server");
            pipe.cmd("INFO").arg("replication");
        }
        pipe.hset_nx(&self.key, EPOCH_FIELD, fresh_epoch).ignore();
        pipe.hgetall(&self.key);
        let read: redis::RedisResult<(Option<String>, Option<String>, HashMap<String, i64>)> =
            if with_info {
                pipe.query_async::<(String, String, HashMap<String, i64>)>(conn)
                    .await
                    .map(|(server, replication, counters)| {
                        (Some(server), Some(replication), counters)
                    })
            } else {
                pipe.query_async::<(HashMap<String, i64>,)>(conn)
                    .await
                    .map(|(counters,)| (None, None, counters))
            };
        let (server, replication, counters) = match read {
            Ok(read) => read,
            Err(e) => {
                // The transaction did not run, so neither did the bumps.
                self.owe(&owed);
                return Err(e);
            }
        };
        if !owed.is_empty() {
            info!(
                kinds = ?owed.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
                "sent the cache generation bumps owed since Redis was unreachable"
            );
        }
        let identity = match (server, replication) {
            (Some(server), Some(replication)) => Some(Identity {
                run_id: info_field(&server, "run_id"),
                replid: info_field(&replication, "master_replid"),
            }),
            _ => None,
        };
        Ok(Snapshot {
            identity,
            epoch: counters.get(EPOCH_FIELD).copied(),
            counters,
        })
    }
}

/// The value of the `name:` line of an `INFO` section.
fn info_field(info: &str, name: &str) -> Option<String> {
    info.lines()
        .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix(':'))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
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
    fn the_identity_is_read_from_info() {
        let server = "# Server\r\nredis_version:7.2.4\r\nrun_id:5d1c0e6f2a\r\ntcp_port:6379\r\n";
        assert_eq!(info_field(server, "run_id").as_deref(), Some("5d1c0e6f2a"));
        let replication = "# Replication\r\nrole:master\r\nmaster_replid:9a8b\r\n\
                           master_replid2:0000\r\n";
        assert_eq!(
            info_field(replication, "master_replid").as_deref(),
            Some("9a8b")
        );
        assert_eq!(
            info_field("# Server\r\nredis_version:7.2.4\r\n", "run_id"),
            None
        );
        assert_eq!(info_field("run_id:\r\n", "run_id"), None);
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

#[cfg(test)]
#[allow(clippy::unwrap_used)] // a poisoned test log should fail the test
mod clear_then_bump_tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    /// The local clear runs, and finishes (it yields first), before the bump
    /// is sent, and once per kind.
    #[tokio::test]
    async fn the_local_clear_is_awaited_before_the_bump() {
        let log: Arc<StdMutex<Vec<String>>> = Arc::default();
        let clear_log = log.clone();
        let hook: LocalClear = Arc::new(move |kind| {
            let log = clear_log.clone();
            Box::pin(async move {
                tokio::task::yield_now().await;
                log.lock().unwrap().push(format!("clear {}", kind.as_str()));
                true
            })
        });
        let bump_log = log.clone();
        clear_then(
            Some(hook),
            &[CacheKind::Items, CacheKind::Items, CacheKind::Menus],
            move |kinds| {
                bump_log
                    .lock()
                    .unwrap()
                    .push(format!("bump {}", kinds.len()));
            },
        )
        .await;
        assert_eq!(
            *log.lock().unwrap(),
            ["clear items", "clear menus", "bump 3"]
        );
    }
}
