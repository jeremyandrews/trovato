//! Edge caching: a Trovato site behind a CDN (B303).
//!
//! An anonymous HTML response can carry `Cache-Control: public` and a list of
//! the tags it was built from, so a CDN caches it and knows what to drop when
//! one of those tags changes. The `edge_cache` [`middleware`](crate::middleware)
//! decides the headers; this module is the other half: the pending set a
//! write adds tags to after it commits ([`purge`], [`purge_everything`]), and
//! the background drain that turns pending tags into one `tap_cache_purge`
//! dispatch to each enabled purge plugin. What a plugin fails is kept for
//! that plugin alone and sent to it again by the next drain (B405), so a
//! written tag reaches every purge plugin at least once and a plugin that
//! keeps failing costs the others nothing: `verification/tla/EdgeCacheDrain.tla`
//! checks it for one plugin.
//!
//! See `docs/deployment/cdn.md` for the full picture, including the
//! write-to-tags table and the two shipped purge plugins.

pub mod tags;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::PgPool;
use tracing::{info, warn};

use crate::state::AppState;
use crate::tap::{DispatchOutcome, RequestServices, RequestState, TapDispatcher};

/// How often the pending set is drained and dispatched.
pub const DRAIN_INTERVAL: Duration = Duration::from_secs(1);

/// Above this many distinct pending tags, a drain asks for everything instead
/// of naming each one.
pub const MAX_PENDING_TAGS: usize = 500;

/// The tap plugins implement to receive a purge.
const TAP_CACHE_PURGE: &str = "tap_cache_purge";

#[derive(Default)]
struct Pending {
    tags: BTreeSet<String>,
    all: bool,
}

impl Pending {
    const fn new() -> Self {
        Self {
            tags: BTreeSet::new(),
            all: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.tags.is_empty() && !self.all
    }

    /// Add `tags`, or everything; past [`MAX_PENDING_TAGS`] named tags this
    /// becomes everything.
    fn add<I, S>(&mut self, tags: I, all: bool)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        if all {
            self.all = true;
        }
        if self.all {
            self.tags.clear();
            return;
        }
        self.tags.extend(tags.into_iter().map(Into::into));
        if self.tags.len() > MAX_PENDING_TAGS {
            self.all = true;
            self.tags.clear();
        }
    }
}

/// What writes recorded since the last drain, for every purge plugin.
static PENDING: Mutex<Pending> = Mutex::new(Pending::new());

/// What the page cache has not yet taken: a Redis failure keeps the batch here,
/// not in `PENDING`, so a purge plugin that already took it is not sent it again.
static PAGE_RETRY: Mutex<Pending> = Mutex::new(Pending::new());

/// What a purge plugin failed, by plugin name, kept for that plugin alone:
/// the next drain sends it again to that plugin and to no other.
static RETRY: Mutex<BTreeMap<String, Pending>> = Mutex::new(BTreeMap::new());

/// Plugins whose last purge failed, so one that keeps failing warns once
/// rather than once a second.
static FAILING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Record that `tags` changed: call it right after the write that changed
/// them commits.
pub fn purge<I, S>(tags: I)
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .add(tags, false);
}

/// Record that something any page of the site `site` may show changed, and nothing
/// any other site shows. Outside a request's site (a single site, a job) that is
/// every page there is.
pub fn purge_of_site(site: uuid::Uuid) {
    if crate::tenant_scope::current().is_some() {
        purge([tags::of_site_tag(site)]);
    } else {
        purge([tags::SITE]);
    }
}

/// Record that everything changed: a stage publish, or an explicit "purge
/// everything" from the admin.
pub fn purge_everything() {
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .add(Vec::<String>::new(), true);
}

/// Whether a purge of everything is pending: for a test that must see a
/// change queue one before any drain sends it.
#[doc(hidden)]
pub fn everything_pending() -> bool {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).all
}

/// Whether a purge of `tag`, or of everything, is pending: for a test that
/// must see a change queue one before any drain sends it.
#[doc(hidden)]
pub fn tag_pending(tag: &str) -> bool {
    let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    pending.all || pending.tags.contains(tag)
}

/// Take whatever is pending, leaving the set empty.
fn take_pending() -> Pending {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *pending)
}

/// What one drain did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrainOutcome {
    /// Nothing was pending.
    Nothing,
    /// Tags were pending, but no enabled plugin implements `tap_cache_purge`:
    /// dropped.
    NoPlugin,
    /// Dispatched. `tags` is empty when `all` is true.
    Dispatched { tags: Vec<String>, all: bool },
    /// A plugin failed its purge (a trap, a time limit, an error such as a
    /// failed queue push): what it was sent is kept for it, and the next
    /// drain sends it again. Other plugins may have taken theirs.
    Failed,
}

/// One drain: take whatever is pending and dispatch it, with whatever each
/// plugin failed last time, to every enabled plugin that implements
/// `tap_cache_purge`. When nothing is pending, or no plugin implements the
/// tap, this costs a lock and a clear and nothing else.
///
/// The drain runs to the end on a task of its own: the pending set is taken
/// before the dispatch, so a caller that stops waiting (an admin request the
/// browser abandoned) must not drop the batch with it.
///
/// Takes the dispatcher and pool directly, rather than an [`AppState`], so a
/// test can dispatch to a plugin it loaded into a dispatcher of its own
/// without needing a whole app built around that plugin, see
/// [`drain_now_with`].
async fn drain(
    dispatcher: &Arc<TapDispatcher>,
    db: &PgPool,
    redis: Option<&redis::Client>,
) -> DrainOutcome {
    let (dispatcher, db, redis) = (Arc::clone(dispatcher), db.clone(), redis.cloned());
    match tokio::spawn(async move { drain_to_the_end(&dispatcher, &db, redis.as_ref()).await })
        .await
    {
        Ok(outcome) => outcome,
        Err(e) => {
            warn!(error = %e, "the CDN purge drain did not finish");
            DrainOutcome::Failed
        }
    }
}

async fn drain_to_the_end(
    dispatcher: &Arc<TapDispatcher>,
    db: &PgPool,
    redis: Option<&redis::Client>,
) -> DrainOutcome {
    let fresh = take_pending();
    // The shared page cache (B313) is invalidated here, whether or not a purge
    // plugin is enabled: the drain is the one place purges leave the process.
    // A failure puts the purge back, so the next drain sends it again.
    // A failure keeps the batch for the page cache alone; plugins are not sent
    // it twice.
    if let Some(redis) = redis {
        let mut batch = std::mem::take(&mut *PAGE_RETRY.lock().unwrap_or_else(|e| e.into_inner()));
        batch.add(fresh.tags.iter().cloned(), fresh.all);
        if !batch.is_empty() {
            let tags: Vec<String> = batch.tags.iter().cloned().collect();
            if let Err(e) = crate::cache::page::invalidate(redis, &tags, batch.all).await {
                warn!(error = %e, "could not invalidate the page cache; the next drain tries again");
                PAGE_RETRY
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .add(tags, batch.all);
            }
        }
    }
    let plugins: Vec<String> = dispatcher
        .registry()
        .get_handlers(TAP_CACHE_PURGE)
        .iter()
        .map(|h| h.plugin.info.name.clone())
        .collect();
    let mut retry = std::mem::take(&mut *RETRY.lock().unwrap_or_else(|e| e.into_inner()));
    // A plugin no longer enabled has nothing left to receive.
    retry.retain(|name, _| plugins.contains(name));
    if plugins.is_empty() {
        return if fresh.is_empty() {
            DrainOutcome::Nothing
        } else {
            DrainOutcome::NoPlugin
        };
    }
    if fresh.is_empty() && retry.is_empty() {
        return DrainOutcome::Nothing;
    }

    let services = RequestServices::for_background(db.clone(), None, None, reqwest::Client::new())
        .with_plugin_runtime(dispatcher.runtime().clone());
    let request_state = RequestState::new(
        crate::services::system_account::context_or_unloaded(db).await,
        services,
    );

    let mut sent = Pending::default();
    let mut failed = false;
    for plugin in &plugins {
        let mut batch = retry.remove(plugin).unwrap_or_default();
        batch.add(fresh.tags.iter().cloned(), fresh.all);
        if batch.is_empty() {
            continue;
        }
        let tags: Vec<&String> = batch.tags.iter().collect();
        let payload = serde_json::json!({ "tags": tags, "all": batch.all }).to_string();
        // A plugin error does not reach the writer that recorded the purge,
        // so the drain owns it: the batch stays with that plugin until it
        // takes it (a purge sent twice costs the CDN nothing; one never sent
        // serves stale pages until `s-maxage`).
        let outcome = dispatcher
            .dispatch_to_plugin_outcome(TAP_CACHE_PURGE, &payload, plugin, request_state.clone())
            .await;
        let mut failing = FAILING.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(outcome, DispatchOutcome::Ok(_)) {
            if failing.remove(plugin) {
                info!(plugin = %plugin, "the CDN purge plugin takes purges again");
            }
            sent.add(batch.tags, batch.all);
        } else {
            failed = true;
            if failing.insert(plugin.clone()) {
                warn!(
                    plugin = %plugin,
                    "a CDN purge plugin failed; its purge stays pending and the next drain \
                     sends it again"
                );
            }
            RETRY
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(plugin.clone())
                .or_default()
                .add(batch.tags, batch.all);
        }
    }

    if failed {
        DrainOutcome::Failed
    } else if sent.is_empty() {
        DrainOutcome::Nothing
    } else {
        DrainOutcome::Dispatched {
            tags: sent.tags.into_iter().collect(),
            all: sent.all,
        }
    }
}

/// Start the background drain. Call once, when the server starts; it runs
/// until the process exits.
pub fn spawn_drain(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(DRAIN_INTERVAL);
        loop {
            tick.tick().await;
            drain(state.tap_dispatcher(), state.db(), page_redis(&state)).await;
        }
    });
}

/// The Redis client the drain invalidates the page cache through: only when
/// the page cache is on, so a site that leaves it off keeps no version hash.
fn page_redis(state: &AppState) -> Option<&redis::Client> {
    state.runtime().page_cache.enabled().then(|| state.redis())
}

/// Drain at once, ignoring the interval: for the admin's manual purge, and
/// for a test that must see the dispatch before it asserts.
#[doc(hidden)]
pub async fn drain_now(state: &AppState) -> DrainOutcome {
    drain(state.tap_dispatcher(), state.db(), page_redis(state)).await
}

/// As [`drain_now`], against an explicit dispatcher and pool rather than a
/// whole [`AppState`]: for a test that loaded a purge plugin into its own
/// [`TapDispatcher`] (see `plugin_queue_v2_test.rs` for the pattern) instead
/// of building a full app around it.
#[doc(hidden)]
pub async fn drain_now_with(dispatcher: &Arc<TapDispatcher>, db: &PgPool) -> DrainOutcome {
    drain(dispatcher, db, None).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// `PENDING` is one process-wide static; serialize every test that
    /// touches it so they cannot interleave.
    static TEST_SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn purge_accumulates_tags() {
        let _guard = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // Each test's assertions are against the one process-wide pending
        // set, so start from a state this test controls.
        purge_everything();
        let _ = take_pending();

        purge(["a".to_string(), "b".to_string()]);
        purge(["b".to_string(), "c".to_string()]);
        let pending = take_pending();
        assert!(!pending.all);
        assert_eq!(
            pending.tags,
            BTreeSet::from(["a".to_string(), "b".to_string(), "c".to_string()])
        );
    }

    #[test]
    fn purge_everything_wins_over_pending_tags() {
        let _guard = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        purge_everything();
        let _ = take_pending();

        purge(["a".to_string()]);
        purge_everything();
        purge(["b".to_string()]);
        let pending = take_pending();
        assert!(pending.all);
        assert!(pending.tags.is_empty(), "everything subsumes named tags");
    }

    #[test]
    fn too_many_distinct_tags_becomes_everything() {
        let _guard = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        purge_everything();
        let _ = take_pending();

        purge((0..=MAX_PENDING_TAGS).map(|n| format!("item:{n}")));
        let pending = take_pending();
        assert!(pending.all, "over the cap must fall back to everything");
        assert!(pending.tags.is_empty());
    }

    #[test]
    fn taking_pending_clears_it() {
        let _guard = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        purge_everything();
        let _ = take_pending();
        assert_eq!(take_pending(), Pending::default());
    }

    impl PartialEq for Pending {
        fn eq(&self, other: &Self) -> bool {
            self.tags == other.tags && self.all == other.all
        }
    }
    impl Eq for Pending {}
    impl std::fmt::Debug for Pending {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Pending")
                .field("tags", &self.tags)
                .field("all", &self.all)
                .finish()
        }
    }
}
