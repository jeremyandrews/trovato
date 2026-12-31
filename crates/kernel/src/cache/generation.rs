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
//! No messages, no origin: a bump of a kind clears the whole kind, a bump for one
//! site ([`bump_tenant`], Items and Permissions) only that site's entries, including
//! on the server that wrote. When Redis cannot be reached the poller logs once
//! and keeps trying, and the caches' own TTLs bound how stale they get (for
//! content types and gather queries, whose entries never expire, their periodic
//! reload does).

use crate::redis_conn::BoundedRedis;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use redis::AsyncCommands;
use tracing::{info, warn};
use uuid::Uuid;

/// The Redis hash holding one counter per kind.
const GENERATION_KEY: &str = "cache:gen";

/// The suffix of the Redis stream that carries the bumps of one site's entries
/// (`cache:gen:scoped`), next to the hash.
const STREAM_SUFFIX: &str = ":scoped";

/// How long the stream keeps an entry, trimmed by the writers (`XADD MINID`).
const STREAM_RETENTION: Duration = Duration::from_secs(600);

/// The longest a server may go between two successful reads of the stream.
/// Past it an entry may have been trimmed unread, so the server clears every
/// kind, as after a Redis reset: half the retention, which leaves room for a
/// writer whose clock is minutes off.
const STREAM_GAP_LIMIT: Duration = Duration::from_secs(300);

/// The most stream entries one poll takes; a fuller stream is read on at once.
const STREAM_BATCH: usize = 2000;

/// The field of the hash holding its epoch. Not a kind's name: those have no
/// leading underscore.
const EPOCH_FIELD: &str = "_epoch";

/// The field of the hash counting the entries ever added to the stream, in the
/// same transaction as each. A watcher compares the count with the entries it
/// reads, so an entry the stream lost (trimmed unread, or the whole key
/// evicted) shows as a shortfall. Not a kind's name.
const SEQ_FIELD: &str = "_scoped_seq";

/// The most distinct sites of one kind a watcher clears one by one in a poll;
/// past it the whole kind goes. Each site's clear leaves a pending predicate
/// in the cache that every read must pass until the cache has swept it, so
/// the number bounds that work.
const SCOPED_COLLAPSE: usize = 32;

/// The most owed per site bumps one poll sends; past it they are sent as
/// whole kind bumps, which a transaction of any size cannot delay.
const OWED_SCOPED_LIMIT: usize = 500;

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
    /// Plugin site policies and which sites enabled which plugins
    /// (`plugin::site_plugins`, hosted tenancy part 10).
    SitePlugins,
    /// Image styles and image sets (`services::image_style`, B478h).
    ImageStyles,
}

impl CacheKind {
    /// Every kind, for a writer that may have touched any of them.
    pub const ALL: [CacheKind; 20] = [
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
        CacheKind::SitePlugins,
        CacheKind::ImageStyles,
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
            CacheKind::SitePlugins => "site_plugins",
            CacheKind::ImageStyles => "image_styles",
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
            "item_type" | "site_item_type" => CacheKind::ContentTypes,
            "category" | "category_tag" | "category_tag_hierarchy" => CacheKind::Categories,
            "gather_query" => CacheKind::Gather,
            "redirect" => CacheKind::Redirects,
            "locale_string" => CacheKind::Locale,
            "menu" | "menu_link" | "url_alias" => CacheKind::Menus,
            "text_format" => CacheKind::TextFormats,
            "site_config" => CacheKind::SiteConfig,
            "language" => CacheKind::Languages,
            "tenant_domain" => CacheKind::TenantDomains,
            "group_type" => CacheKind::GroupTypes,
            "lens_config" | "site_lens_config" => CacheKind::Lenses,
            "vote_kind" => CacheKind::VoteKinds,
            "plugin_site_policy" | "plugin_tenant" => CacheKind::SitePlugins,
            "image_style" | "image_set" => CacheKind::ImageStyles,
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
    if let Some(generations) = GLOBAL.get() {
        generations.bump_all(kinds);
    }
}

/// Tell every server, this one included, to clear `kind`'s entries of one
/// site and no other site's.
///
/// For a write that belongs to `tenant` alone, on a kind whose caches key
/// their entries by site (a cache that cannot tell which entries are a site's
/// clears the whole kind, as [`bump`] does). Sent as an entry in a Redis
/// stream, not a counter, so a poll costs what was written, not how many
/// sites there are. Owed when Redis cannot be reached, like [`bump`].
pub fn bump_tenant(kind: CacheKind, tenant: Uuid) {
    if let Some(generations) = GLOBAL.get() {
        generations.bump_tenant(kind, tenant);
    }
}

/// Bump `kinds` and wait for Redis to answer: for a command line process,
/// which exits as soon as it is done, and so reports a failure rather than
/// owing the bump.
pub async fn bump_now(redis: &redis::Client, kinds: &[CacheKind]) -> anyhow::Result<()> {
    increment(redis, GENERATION_KEY, kinds, &[]).await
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

/// [`Generations::settled`] for this process's bumps ([`init`]) and the
/// watchers on the same Redis: wait until this server has acted on every bump
/// it sent before the call, or `within` passes (`false`). `true` at once in a
/// process that never called [`init`]. For tests.
#[doc(hidden)]
pub async fn settled(within: Duration) -> bool {
    match GLOBAL.get() {
        Some(generations) => generations.settled(within).await,
        None => true,
    }
}

/// The stream next to the counters hash `key`.
fn stream_key(key: &str) -> String {
    format!("{key}{STREAM_SUFFIX}")
}

/// Queue the bumps in `pipe`: a counter increment for each of `kinds` and a
/// stream entry for each of `scoped`. The stream is trimmed by age as it is
/// written, so it holds what a server that polls at all can still need.
fn queue_bumps(
    pipe: &mut redis::Pipeline,
    key: &str,
    kinds: &[CacheKind],
    scoped: &[(CacheKind, Uuid)],
) {
    for kind in kinds {
        pipe.hincr(key, kind.as_str(), 1).ignore();
    }
    if scoped.is_empty() {
        return;
    }
    let stream = stream_key(key);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let oldest = now.saturating_sub(STREAM_RETENTION.as_millis());
    for (kind, tenant) in scoped {
        pipe.cmd("XADD")
            .arg(&stream)
            .arg("MINID")
            .arg("~")
            .arg(format!("{oldest}-0"))
            .arg("*")
            .arg("k")
            .arg(kind.as_str())
            .arg("t")
            .arg(tenant.to_string())
            .ignore();
        pipe.hincr(key, SEQ_FIELD, 1).ignore();
    }
}

async fn increment(
    redis: &redis::Client,
    key: &str,
    kinds: &[CacheKind],
    scoped: &[(CacheKind, Uuid)],
) -> anyhow::Result<()> {
    let mut conn = redis.bounded_connection().await?;
    let mut pipe = redis::pipe();
    pipe.atomic();
    queue_bumps(&mut pipe, key, kinds, scoped);
    match pipe.query_async::<()>(&mut conn).await {
        Ok(()) => Ok(()),
        Err(e) if !scoped.is_empty() && !e.is_io_error() && !e.is_timeout() => {
            // Redis refuses the stream commands (an ACL): bump the kinds
            // whole, which every server reads.
            let mut whole = kinds.to_vec();
            for (kind, _) in scoped {
                if !whole.contains(kind) {
                    whole.push(*kind);
                }
            }
            let mut pipe = redis::pipe();
            pipe.atomic();
            queue_bumps(&mut pipe, key, &whole, &[]);
            pipe.query_async::<()>(&mut conn).await?;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// What a watcher tells a cache to drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Invalidation {
    /// Everything of one kind, for every site.
    Kind(CacheKind),
    /// One site's entries of one kind; every other site's stay.
    Tenant(CacheKind, Uuid),
}

impl Invalidation {
    /// The kind it concerns.
    pub fn kind(self) -> CacheKind {
        match self {
            Invalidation::Kind(kind) | Invalidation::Tenant(kind, _) => kind,
        }
    }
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
    // A scoped bump clears the whole kind for a watcher that cannot clear one
    // site's entries.
    spawn_watcher_scoped_from(redis, baseline, move |invalidation| {
        clear(invalidation.kind())
    });
}

/// [`spawn_watcher_from`] for caches that can drop one site's entries: `clear`
/// gets an [`Invalidation::Tenant`] for a [`bump_tenant`], and may clear the
/// whole kind instead when the kind's cache cannot tell a site's entries.
pub fn spawn_watcher_scoped_from<F, Fut, O>(
    redis: redis::Client,
    baseline: Option<Baseline>,
    clear: F,
) where
    F: Fn(Invalidation) -> Fut + Send + 'static,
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
    /// One site's entries of a kind, likewise.
    owed_scoped: Mutex<HashSet<(CacheKind, Uuid)>>,
    /// What [`Self::take_baseline`] read, for the first watcher to start from.
    baseline: Mutex<Option<Snapshot>>,
    /// How many bumps this process has started sending to the hash, ever.
    started: std::sync::atomic::AtomicU64,
    /// How many of them are still on their way to Redis.
    in_flight: tokio::sync::watch::Sender<usize>,
    /// The most bumps [`Self::settled`] has seen every watcher act on.
    settled_through: std::sync::atomic::AtomicU64,
    /// One counter per watcher of this hash: the polls it has finished.
    polls: Mutex<Vec<tokio::sync::watch::Receiver<u64>>>,
}

/// One bump on its way to Redis, counted in [`Generations::in_flight`] until
/// it is dropped: when the send finished, failed (and is owed), or its task
/// was dropped with the runtime.
struct InFlight(Arc<Generations>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.in_flight.send_modify(|n| *n = n.saturating_sub(1));
    }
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

/// Stream entries as Redis returns them: an id and its field and value list.
type Entries = Vec<(String, Vec<String>)>;

/// What one poll's transaction returned: `INFO server` and `INFO replication`
/// when asked, the hash, the newest stream entry, and the entries from the
/// position on.
type RawPoll = (
    Option<String>,
    Option<String>,
    HashMap<String, i64>,
    Entries,
    Entries,
);

/// What one poll read.
struct Snapshot {
    identity: Option<Identity>,
    epoch: Option<i64>,
    counters: HashMap<String, i64>,
    /// When it was read, to tell a gap longer than the stream keeps.
    at: Instant,
    /// The newest stream entry this read saw, whatever it was.
    stream_last: Option<String>,
    /// Where the next read of the stream starts, after this one: the last
    /// entry taken, or the newest one there is.
    pos: String,
    /// The stream entries after the position this read started from.
    scoped: Vec<(CacheKind, Uuid)>,
    /// A stream entry this server cannot read (a kind it does not know), so
    /// the read says nothing about which site's entries changed.
    unreadable: bool,
    /// The read stopped at [`STREAM_BATCH`] entries and the stream has more.
    more: bool,
    /// The stream's entry count in the hash when this was read.
    seq: i64,
    /// How many stream entries this read took, readable or not.
    taken: usize,
    /// The count at `pos`: what the entries consumed so far add up to.
    consumed: i64,
    /// Whether the stream was read at all (not, when Redis refuses it).
    streamed: bool,
}

impl Generations {
    /// The generations in the hash `key` on `redis`.
    pub fn new(redis: redis::Client, key: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            redis,
            key: key.into(),
            owed: Mutex::new(HashSet::new()),
            owed_scoped: Mutex::new(HashSet::new()),
            baseline: Mutex::new(None),
            started: std::sync::atomic::AtomicU64::new(0),
            in_flight: tokio::sync::watch::Sender::new(0),
            settled_through: std::sync::atomic::AtomicU64::new(0),
            polls: Mutex::new(Vec::new()),
        })
    }

    /// [`bump_all`] against this hash.
    pub fn bump(self: &Arc<Self>, kind: CacheKind) {
        self.bump_all(&[kind]);
    }

    /// [`bump_all`] against this hash:
    /// sent from a background task, owed when it fails.
    pub fn bump_all(self: &Arc<Self>, kinds: &[CacheKind]) {
        self.send(kinds, &[]);
    }

    /// [`bump_tenant`] against this hash.
    pub fn bump_tenant(self: &Arc<Self>, kind: CacheKind, tenant: Uuid) {
        self.send(&[], &[(kind, tenant)]);
    }

    fn send(self: &Arc<Self>, kinds: &[CacheKind], scoped: &[(CacheKind, Uuid)]) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            // No runtime to send it from: owe it, for a poller to send.
            self.owe(kinds);
            self.owe_scoped(scoped);
            return;
        };
        let this = Arc::clone(self);
        let kinds = kinds.to_vec();
        let scoped = scoped.to_vec();
        self.started
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.in_flight.send_modify(|n| *n += 1);
        let sending = InFlight(Arc::clone(self));
        handle.spawn(async move {
            let _sending = sending;
            if let Err(e) = increment(&this.redis, &this.key, &kinds, &scoped).await {
                this.owe(&kinds);
                this.owe_scoped(&scoped);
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

    /// Whether this process owes a bump of `kind` for `tenant` alone.
    pub fn owes_tenant(&self, kind: CacheKind, tenant: Uuid) -> bool {
        self.owed_scoped_set().contains(&(kind, tenant))
    }

    fn owed_scoped_set(&self) -> std::sync::MutexGuard<'_, HashSet<(CacheKind, Uuid)>> {
        self.owed_scoped.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn owe_scoped(&self, scoped: &[(CacheKind, Uuid)]) {
        self.owed_scoped_set().extend(scoped.iter().copied());
    }

    /// Wait until every watcher of this hash has acted on every bump this
    /// process sent to it before the call; `false` when that took longer
    /// than `within`. For tests that count what a request does with warm
    /// caches: a clear that lands between warming them and the request makes
    /// the request read again.
    ///
    /// Event driven, not a guess at how long a send and a poll take: it
    /// waits for the bumps on their way to Redis, then for two more polls of
    /// each watcher, the second of which read the hash after every one of
    /// them was there (a bump owed meanwhile is sent in such a poll's own
    /// transaction). Returns at once when nothing was sent since the last
    /// call that returned `true`.
    #[doc(hidden)]
    pub async fn settled(&self, within: Duration) -> bool {
        use std::sync::atomic::Ordering;
        let target = self.started.load(Ordering::SeqCst);
        if target <= self.settled_through.load(Ordering::SeqCst) {
            return true;
        }
        let wait = async {
            let mut in_flight = self.in_flight.subscribe();
            // The sender lives as long as `self`, so this only ends at zero.
            let _ = in_flight.wait_for(|n| *n == 0).await;
            let watchers: Vec<_> = self.polls.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for mut polls in watchers {
                let from = *polls.borrow_and_update();
                // A watcher that has stopped has nothing left to clear.
                let _ = polls.wait_for(|done| *done >= from + 2).await;
            }
        };
        if tokio::time::timeout(within, wait).await.is_err() {
            return false;
        }
        self.settled_through.fetch_max(target, Ordering::SeqCst);
        true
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
            Ok(mut conn) => {
                self.poll_with_fallback(&mut conn, &mut true, &mut true, "0-0")
                    .await
            }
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
        self.spawn_watcher_scoped(move |invalidation| clear(invalidation.kind()));
    }

    /// [`spawn_watcher_scoped_from`] on this hash, from the baseline
    /// [`Self::take_baseline`] kept, if any.
    pub fn spawn_watcher_scoped<F, Fut, O>(self: &Arc<Self>, clear: F)
    where
        F: Fn(Invalidation) -> Fut + Send + 'static,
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
        F: Fn(Invalidation) -> Fut + Send + 'static,
        Fut: Future<Output = O> + Send,
        O: ClearOutcome,
    {
        let this = Arc::clone(self);
        let (polled, polls) = tokio::sync::watch::channel(0_u64);
        self.polls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(polls);
        tokio::spawn(async move {
            let mut seen: Option<Snapshot> = baseline;
            // Invalidations whose clear reported failure: tried again on every poll.
            let mut uncleared: HashSet<Invalidation> = HashSet::new();
            // The last read left stream entries unread: read again at once.
            let mut again = false;
            let mut conn = None;
            let mut failing = false;
            let mut ask_info = true;
            let mut ask_stream = true;
            let mut warned_no_info = false;
            let mut tick = tokio::time::interval(poll_interval());
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                if !std::mem::take(&mut again) {
                    tick.tick().await;
                }
                // A clear that failed is tried again on every poll, Redis or
                // not: the change it was for is already in the past.
                for invalidation in std::mem::take(&mut uncleared) {
                    if !clear(invalidation).await.cleared() {
                        uncleared.insert(invalidation);
                    }
                }
                let after = seen.as_ref().map_or("0-0", |s| s.pos.as_str()).to_string();
                let read = match conn.as_mut() {
                    Some(c) => {
                        this.poll_with_fallback(c, &mut ask_info, &mut ask_stream, &after)
                            .await
                    }
                    None => match this.redis.bounded_connection().await {
                        Ok(mut c) => {
                            let r = this
                                .poll_with_fallback(&mut c, &mut ask_info, &mut ask_stream, &after)
                                .await;
                            conn = Some(c);
                            r
                        }
                        Err(e) => Err(e),
                    },
                };
                let mut current = match read {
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
                        if current.epoch != previous.epoch || current.identity != previous.identity
                        {
                            info!(
                                "Redis restarted, failed over or lost the cache generations; \
                                 clearing every cache"
                            );
                            true
                        } else if current.at.duration_since(previous.at) > STREAM_GAP_LIMIT {
                            info!(
                                "cache generations not read for longer than the stream of \
                                 per site bumps keeps; clearing every cache"
                            );
                            true
                        } else if current.streamed && previous.streamed && {
                            // Every entry added since the position must be there to
                            // read: a shortfall is one the stream lost (trimmed
                            // unread, or the key evicted).
                            let added = current.seq - previous.consumed;
                            if current.more {
                                added <= current.taken as i64
                            } else {
                                added != current.taken as i64
                            }
                        } {
                            info!(
                                "the stream of per site bumps lost entries; clearing every cache"
                            );
                            true
                        } else if current.unreadable {
                            info!("a per site bump this server cannot read; clearing every cache");
                            true
                        } else {
                            false
                        }
                    }
                };
                if reset {
                    // Start the stream over from its newest entry, read in the
                    // same transaction as the counters.
                    current.pos = current
                        .stream_last
                        .clone()
                        .unwrap_or_else(|| "0-0".to_string());
                    current.more = false;
                } else if let Some(previous) = &seen {
                    current.consumed = if current.more {
                        previous.consumed + current.taken as i64
                    } else {
                        current.seq
                    };
                }
                // A kind that changed whole needs no per site clear.
                let mut whole: HashSet<CacheKind> = HashSet::new();
                for kind in CacheKind::ALL {
                    let changed = reset
                        || seen.as_ref().is_some_and(|previous| {
                            current.counters.get(kind.as_str())
                                != previous.counters.get(kind.as_str())
                        });
                    if changed {
                        whole.insert(kind);
                        if !clear(Invalidation::Kind(kind)).await.cleared() {
                            uncleared.insert(Invalidation::Kind(kind));
                        }
                    }
                }
                // Many sites of one kind in one poll: the whole kind, which
                // leaves no pending predicate behind in the cache.
                let mut sites: HashMap<CacheKind, HashSet<Uuid>> = HashMap::new();
                for (kind, tenant) in &current.scoped {
                    sites.entry(*kind).or_default().insert(*tenant);
                }
                for (kind, tenants) in sites {
                    if !reset && !whole.contains(&kind) && tenants.len() > SCOPED_COLLAPSE {
                        whole.insert(kind);
                        if !clear(Invalidation::Kind(kind)).await.cleared() {
                            uncleared.insert(Invalidation::Kind(kind));
                        }
                    }
                }
                let mut done: HashSet<(CacheKind, Uuid)> = HashSet::new();
                if !reset {
                    for (kind, tenant) in std::mem::take(&mut current.scoped) {
                        if whole.contains(&kind) || !done.insert((kind, tenant)) {
                            continue;
                        }
                        let invalidation = Invalidation::Tenant(kind, tenant);
                        if !clear(invalidation).await.cleared() {
                            uncleared.insert(invalidation);
                        }
                    }
                }
                again = current.more;
                seen = Some(current);
                polled.send_modify(|done| *done += 1);
            }
        });
    }

    /// [`Self::poll`], and once more without `INFO` if Redis refused the
    /// first attempt with a command error (an ACL, a managed Redis that
    /// blocks it). `ask_info` remembers that for later polls.
    async fn poll_with_fallback(
        &self,
        conn: &mut crate::redis_conn::SharedConnection,
        ask_info: &mut bool,
        ask_stream: &mut bool,
        after: &str,
    ) -> redis::RedisResult<Snapshot> {
        let command_error = |e: &redis::RedisError| {
            !(e.is_io_error()
                || e.is_timeout()
                || e.is_connection_dropped()
                || e.is_connection_refusal())
        };
        let mut read = self.poll(conn, *ask_info, *ask_stream, after).await;
        if matches!(&read, Err(e) if *ask_info && command_error(e)) {
            *ask_info = false;
            read = self.poll(conn, false, *ask_stream, after).await;
        }
        if matches!(&read, Err(e) if *ask_stream && command_error(e)) {
            *ask_stream = false;
            warn!(
                "Redis refuses the stream commands, so a write on one site clears that kind \
                 for every site; allow XADD, XRANGE and XREVRANGE for this Redis user"
            );
            read = self.poll(conn, *ask_info, false, after).await;
        }
        read
    }

    /// One poll, in one round trip and one transaction: send what this
    /// process owes, read which Redis process answers and in which role, set
    /// the epoch if it is missing, read the hash, and read the stream of
    /// per site bumps from the entry after `after`.
    async fn poll(
        &self,
        conn: &mut crate::redis_conn::SharedConnection,
        with_info: bool,
        with_stream: bool,
        after: &str,
    ) -> redis::RedisResult<Snapshot> {
        let mut owed: Vec<CacheKind> = std::mem::take(&mut *self.owed_set()).into_iter().collect();
        let mut owed_scoped: Vec<(CacheKind, Uuid)> = std::mem::take(&mut *self.owed_scoped_set())
            .into_iter()
            .collect();
        if owed_scoped.len() > OWED_SCOPED_LIMIT || !with_stream {
            // An outage that touched many sites (or a Redis without streams):
            // send whole kind bumps, a bounded transaction that is only ever
            // too thorough.
            for (kind, _) in std::mem::take(&mut owed_scoped) {
                if !owed.contains(&kind) {
                    owed.push(kind);
                }
            }
        }
        // Positive and never zero.
        let fresh_epoch = (rand::random::<i64>() & i64::MAX) | 1;
        let stream = stream_key(&self.key);
        let mut pipe = redis::pipe();
        pipe.atomic();
        queue_bumps(&mut pipe, &self.key, &owed, &owed_scoped);
        if with_info {
            pipe.cmd("INFO").arg("server");
            pipe.cmd("INFO").arg("replication");
        }
        pipe.hset_nx(&self.key, EPOCH_FIELD, fresh_epoch).ignore();
        pipe.hgetall(&self.key);
        // The newest entry, and the entries from `after` on (inclusive, which
        // every Redis with streams takes; `after` itself is dropped below).
        if with_stream {
            pipe.cmd("XREVRANGE")
                .arg(&stream)
                .arg("+")
                .arg("-")
                .arg("COUNT")
                .arg(1);
            pipe.cmd("XRANGE")
                .arg(&stream)
                .arg(after)
                .arg("+")
                .arg("COUNT")
                .arg(STREAM_BATCH + 2);
        } else {
            // Without stream access: two reads of a key that is never there.
            let none = format!("{stream}:off");
            pipe.cmd("LRANGE").arg(&none).arg(0).arg(0);
            pipe.cmd("LRANGE").arg(&none).arg(0).arg(0);
        }
        let read: redis::RedisResult<RawPoll> = if with_info {
            pipe.query_async::<(String, String, HashMap<String, i64>, Entries, Entries)>(conn)
                .await
                .map(|(server, replication, counters, newest, entries)| {
                    (Some(server), Some(replication), counters, newest, entries)
                })
        } else {
            pipe.query_async::<(HashMap<String, i64>, Entries, Entries)>(conn)
                .await
                .map(|(counters, newest, entries)| (None, None, counters, newest, entries))
        };
        let (server, replication, counters, newest, entries) = match read {
            Ok(read) => read,
            Err(e) => {
                // The transaction did not run, so neither did the bumps.
                self.owe(&owed);
                self.owe_scoped(&owed_scoped);
                return Err(e);
            }
        };
        if !owed.is_empty() || !owed_scoped.is_empty() {
            info!(
                kinds = ?owed.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
                site_bumps = owed_scoped.len(),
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
        let stream_last = newest.into_iter().next().map(|(id, _)| id);
        let mut scoped = Vec::new();
        let mut unreadable = false;
        let mut more = false;
        // Where the next read starts: the newest entry there is, or, when
        // this read stopped short of it, the last entry taken.
        let mut last_taken = None;
        let mut taken = 0;
        for (id, fields) in entries.into_iter().filter(|(id, _)| id != after) {
            if taken >= STREAM_BATCH {
                more = true;
                break;
            }
            match parse_entry(&fields) {
                Some(entry) => scoped.push(entry),
                None => unreadable = true,
            }
            taken += 1;
            last_taken = Some(id);
        }
        // A first read has no position to be behind: it starts at the newest.
        if after == "0-0" && more {
            // More than a batch before any position: no telling which sites.
            more = false;
            unreadable = true;
        }
        let pos = match (more, last_taken) {
            (true, Some(id)) => id,
            _ => stream_last.clone().unwrap_or_else(|| after.to_string()),
        };
        let counters_seq = counters.get(SEQ_FIELD).copied().unwrap_or(0);
        Ok(Snapshot {
            identity,
            epoch: counters.get(EPOCH_FIELD).copied(),
            counters,
            at: Instant::now(),
            stream_last,
            pos,
            scoped,
            unreadable,
            more,
            seq: counters_seq,
            taken,
            consumed: counters_seq,
            streamed: with_stream,
        })
    }
}

/// The kind and site a stream entry's fields (`k`, kind; `t`, site) name.
pub(crate) fn parse_entry(fields: &[String]) -> Option<(CacheKind, Uuid)> {
    let (mut kind, mut tenant) = (None, None);
    for pair in fields.chunks_exact(2) {
        match pair[0].as_str() {
            "k" => kind = CacheKind::from_name(&pair[1]),
            "t" => tenant = Uuid::parse_str(&pair[1]).ok(),
            _ => {}
        }
    }
    Some((kind?, tenant?))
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
