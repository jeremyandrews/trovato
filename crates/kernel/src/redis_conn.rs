//! The one place the kernel opens an async Redis connection (B247).
//!
//! `redis::Client::get_multiplexed_async_connection()` has no timeout of any
//! kind: not on the connect, and not on a command once connected. When the peer
//! stops answering without closing the connection (a black-holed route, a SYN
//! flood, a network partition) the await simply never returns. That is how one
//! cron run sat in its queue pop for ten hours in production while its lock was
//! renewed and every later cron tick was skipped behind it.
//!
//! Every async connection the kernel opens goes through [`BoundedRedis`]
//! instead, so every caller gets a connection timeout and a per-command
//! response timeout, and a Redis that goes silent turns into an ordinary error
//! the caller already handles. The test at the bottom of this file fails the
//! build if any other kernel source opens a connection directly.
//!
//! Sessions do not use this client: they go through the `fred` pool in
//! [`crate::session`], which is given the same two values.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use redis::aio::{ConnectionLike, ConnectionManager, ConnectionManagerConfig};
use redis::{Client, ErrorKind, RedisError, RedisFuture, RedisResult};
use tokio::sync::OnceCell;

/// How long opening a connection may take, setup commands included.
///
/// A healthy Redis on the same network accepts and answers setup in
/// milliseconds; five seconds is room for a slow DNS answer or a busy server,
/// and short enough that a request waiting on it is not left hanging. Matches
/// the session pool's command timeout.
pub const REDIS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long one command may wait for its reply.
///
/// Every command the kernel sends is a single-key operation, a short Lua
/// script, or a bounded scan, which Redis answers in well under a millisecond.
/// Five seconds is generous for any of them under load and is the same bound
/// the session pool already uses (`default_command_timeout`), so a Redis that
/// has stopped answering fails every caller in the same way at the same time.
pub const REDIS_RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long one Redis connection may be used before a new one replaces it
/// (BG16e), the Postgres pool's own maximum.
///
/// A connection outlives what it was opened to: after a failover it can still
/// lead to the old primary, now a replica, and nothing closes it. A lifetime
/// bounds how long any such leftover can last.
pub const REDIS_MAX_LIFETIME: Duration = Duration::from_secs(30 * 60);

/// How long a Redis connection may go unused before it is replaced rather than
/// trusted (BG16e), the Postgres pool's own idle timeout.
///
/// A firewall or NAT forgets a silent connection without telling either end,
/// and the next command on it would wait out [`REDIS_RESPONSE_TIMEOUT`].
pub const REDIS_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Hands out the shared, bounded Redis connection. Implemented for
/// [`redis::Client`].
///
/// One multiplexed connection serves every caller of a server, so a page view
/// opens no connection of its own. Commands that block or hold connection
/// state (`BLPOP`, `SUBSCRIBE`, `WATCH`, `SELECT`, `CLIENT`) must not be sent
/// over it; none of the kernel's callers sends one.
pub trait BoundedRedis {
    /// A handle on the shared connection, with [`REDIS_CONNECT_TIMEOUT`] on
    /// every connect and [`REDIS_RESPONSE_TIMEOUT`] on every command sent over
    /// it.
    ///
    /// The first call connects. A connection that Redis closes is replaced by
    /// the manager on the next command; one that stops answering (a black
    /// hole, where no close ever arrives) is dropped by the handle when a
    /// command times out, and the next call connects afresh. So a Redis that
    /// goes away and returns is picked up without a restart. When a connect
    /// fails nothing is cached and the next call tries again, so a Redis that
    /// is down at startup fails as it did when every call opened its own
    /// connection.
    fn bounded_connection(&self) -> impl Future<Output = RedisResult<SharedConnection>> + Send;
}

/// One shared connection per (server, runtime). The runtime is part of the key
/// because the connection's driver task lives on the runtime that built it. A
/// running server has one runtime; each test runtime gets its own connection.
type Key = (u64, Option<tokio::runtime::Id>);

type Cell = Arc<OnceCell<Opened>>;

/// A connection and its age, which decide together when it is replaced.
struct Opened {
    manager: ConnectionManager,
    /// When it was opened and when a command was last sent over it, both in
    /// milliseconds on [`now_ms`]'s clock.
    opened: AtomicI64,
    used: AtomicI64,
    /// Its server refused a write as read only: a failover made it a replica.
    demoted: AtomicBool,
}

/// How long a spent connection is used on when a new one cannot be had, before
/// the next try: a Redis that is away must not cost every command a connect.
const REDIS_RENEW_RETRY: Duration = Duration::from_secs(30);

impl Opened {
    /// Whether it leads to a demoted server, or is past [`REDIS_MAX_LIFETIME`]
    /// or [`REDIS_IDLE_TIMEOUT`].
    fn is_spent(&self) -> bool {
        if self.demoted.load(Ordering::Relaxed) {
            return true;
        }
        let now = now_ms();
        let past = |since: &AtomicI64, limit: Duration| {
            u128::try_from(now - since.load(Ordering::Relaxed))
                .is_ok_and(|age| age >= limit.as_millis())
        };
        past(&self.opened, REDIS_MAX_LIFETIME) || past(&self.used, REDIS_IDLE_TIMEOUT)
    }

    /// Keep using it for [`REDIS_RENEW_RETRY`], whatever its age.
    fn postpone(&self) {
        let ms = |d: Duration| i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
        self.demoted.store(false, Ordering::Relaxed);
        self.opened.store(
            now_ms() - ms(REDIS_MAX_LIFETIME) + ms(REDIS_RENEW_RETRY),
            Ordering::Relaxed,
        );
    }
}

/// Milliseconds since this process first asked: a clock that never goes back.
fn now_ms() -> i64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    i64::try_from(START.elapsed().as_millis()).unwrap_or(i64::MAX)
}

static SHARED: LazyLock<Mutex<HashMap<Key, Cell>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn shared() -> std::sync::MutexGuard<'static, HashMap<Key, Cell>> {
    SHARED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A clone of the shared connection. Use it like any redis connection
/// (`&mut conn` with `redis::cmd(..).query_async` or `AsyncCommands`).
///
/// The redis crate's manager replaces a connection that errors or is closed,
/// but a response timeout is not one of those: the socket is still open, so
/// every later command would wait out its own five seconds on it until the
/// operating system gave the socket up. A command that times out, or fails
/// because the manager could not set a new connection up (authentication, a
/// server still loading), therefore removes the shared connection, and the next
/// [`BoundedRedis::bounded_connection`] builds a new one.
///
/// A handle held for long (the cache generation watcher's) moves to a new
/// connection by itself at [`REDIS_MAX_LIFETIME`], after
/// [`REDIS_IDLE_TIMEOUT`], and once any handle on the connection was refused a
/// write as read only. The old one closes once the last command on it has
/// its answer, so replacing it fails nothing.
#[derive(Clone)]
pub struct SharedConnection {
    client: Client,
    manager: ConnectionManager,
    key: Key,
    cell: Cell,
}

impl SharedConnection {
    /// Drop the shared connection if it is still the one this handle came from.
    fn note(&self, error: &RedisError) {
        if should_replace(error, self.manager.get_db()) {
            if error.kind() == ErrorKind::ReadOnly
                && let Some(opened) = self.cell.get()
            {
                opened.demoted.store(true, Ordering::Relaxed);
            }
            retire(&self.key, &self.cell);
        }
    }

    /// [`Self::note`] for a command's reply. The crate hands an error the server
    /// answered with (`READONLY`, `LOADING`) back as a value here, and makes an
    /// `Err` of it only when the caller converts the reply. What a command is
    /// refused for in itself says nothing about the connection, on any database.
    fn note_reply(&self, reply: &redis::Value) {
        match reply {
            redis::Value::ServerError(error) => {
                let error = RedisError::from(error.clone());
                if should_replace(&error, 0) {
                    self.note(&error);
                }
            }
            redis::Value::Array(replies) => replies.iter().for_each(|r| self.note_reply(r)),
            _ => {}
        }
    }

    /// Move to a new connection if this one is spent, and mark it used. When a
    /// new one cannot be had the old one is used: it may still work, and if it
    /// does not its own error says so.
    async fn renew(&mut self) {
        if self.cell.get().is_some_and(Opened::is_spent) {
            retire(&self.key, &self.cell);
            if let Ok(fresh) = self.client.bounded_connection().await {
                *self = fresh;
            } else if let Some(opened) = self.cell.get() {
                opened.postpone();
            }
        }
        if let Some(opened) = self.cell.get() {
            opened.used.store(now_ms(), Ordering::Relaxed);
        }
    }
}

/// Take `cell` out of the registry if it is still the one registered under
/// `key`, so the next caller connects afresh.
fn retire(key: &Key, cell: &Cell) {
    let mut map = shared();
    if map
        .get(key)
        .is_some_and(|current| Arc::ptr_eq(current, cell))
    {
        map.remove(key);
    }
}

/// A hash of the client's connection settings, so the registry keeps no copy of
/// them (the password is one).
fn config_hash(client: &Client) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{:?}", client.get_connection_info()).hash(&mut hasher);
    hasher.finish()
}

/// Whether a failed command means the shared connection should be rebuilt.
///
/// A timeout, a failed set up (authentication, a server still loading), and a
/// write refused as read only: the server was the primary and a failover made it
/// a replica, while the address already names the new primary.
/// Against a database other than 0 the manager's reconnect sends `SELECT`, and
/// a refusal comes back as a response error that the manager keeps for every
/// later command, so there a response error rebuilds it too.
fn should_replace(error: &RedisError, db: i64) -> bool {
    error.is_timeout()
        || matches!(
            error.kind(),
            ErrorKind::AuthenticationFailed | ErrorKind::BusyLoadingError | ErrorKind::ReadOnly
        )
        || (db != 0 && error.kind() == ErrorKind::ResponseError)
}

impl ConnectionLike for SharedConnection {
    fn req_packed_command<'a>(&'a mut self, cmd: &'a redis::Cmd) -> RedisFuture<'a, redis::Value> {
        Box::pin(async move {
            self.renew().await;
            let result = self.manager.req_packed_command(cmd).await;
            match &result {
                Ok(reply) => self.note_reply(reply),
                Err(e) => self.note(e),
            }
            result
        })
    }

    fn req_packed_commands<'a>(
        &'a mut self,
        cmd: &'a redis::Pipeline,
        offset: usize,
        count: usize,
    ) -> RedisFuture<'a, Vec<redis::Value>> {
        Box::pin(async move {
            self.renew().await;
            let result = self.manager.req_packed_commands(cmd, offset, count).await;
            match &result {
                Ok(replies) => replies.iter().for_each(|reply| self.note_reply(reply)),
                Err(e) => self.note(e),
            }
            result
        })
    }

    fn get_db(&self) -> i64 {
        self.manager.get_db()
    }
}

impl BoundedRedis for Client {
    fn bounded_connection(&self) -> impl Future<Output = RedisResult<SharedConnection>> + Send {
        let key: Key = (
            config_hash(self),
            tokio::runtime::Handle::try_current().ok().map(|h| h.id()),
        );
        let cell = {
            let mut map = shared();
            let cell = map.entry(key).or_default();
            if cell.get().is_some_and(Opened::is_spent) {
                *cell = Cell::default();
            }
            cell.clone()
        };
        let client = self.clone();
        // Boxed so the callers' async bodies stay shallow to lay out.
        Box::pin(async move {
            // One bound for the wait too: the cell lets one connect run at a time, and
            // callers queued behind a hung one would otherwise each wait out their
            // own turn.
            let manager = tokio::time::timeout(
                REDIS_CONNECT_TIMEOUT,
                cell.get_or_try_init(|| async {
                    let manager = connect(client.clone()).await?;
                    Ok::<_, RedisError>(Opened {
                        manager,
                        opened: AtomicI64::new(now_ms()),
                        used: AtomicI64::new(now_ms()),
                        demoted: AtomicBool::new(false),
                    })
                }),
            )
            .await
            .map_err(|_| {
                RedisError::from(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out waiting for the shared Redis connection",
                ))
            })??
            .manager
            .clone();
            Ok(SharedConnection {
                client,
                manager,
                key,
                cell,
            })
        })
    }
}

async fn connect(client: Client) -> RedisResult<ConnectionManager> {
    // No retries inside the manager: a failed connect surfaces as an error
    // within `REDIS_CONNECT_TIMEOUT`, and the next command tries again, so a
    // caller waits no longer than it did before.
    let config = ConnectionManagerConfig::new()
        .set_connection_timeout(REDIS_CONNECT_TIMEOUT)
        .set_response_timeout(REDIS_RESPONSE_TIMEOUT)
        .set_number_of_retries(0);
    ConnectionManager::new_with_config(client, config).await
}

/// Lets an integration test make the shared connection old without waiting.
/// Compiled only for the kernel's own tests.
#[cfg(feature = "test-hooks")]
pub mod test_hooks {
    use super::{Client, Duration, Ordering, config_hash, shared};

    /// Make every shared connection of `client` older, and longer unused, by
    /// `by`.
    pub fn age(client: &Client, by: Duration) {
        let by = i64::try_from(by.as_millis()).unwrap_or(i64::MAX);
        for (_, cell) in shared()
            .iter()
            .filter(|((hash, _), _)| *hash == config_hash(client))
        {
            if let Some(opened) = cell.get() {
                opened.opened.fetch_sub(by, Ordering::Relaxed);
                opened.used.fetch_sub(by, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::Path;

    #[test]
    fn which_errors_rebuild_the_shared_connection() {
        use redis::{ErrorKind, RedisError};
        let response: RedisError = (ErrorKind::ResponseError, "NOPERM").into();
        assert!(
            !super::should_replace(&response, 0),
            "a refused command is not a broken connection"
        );
        assert!(
            super::should_replace(&response, 3),
            "a refused SELECT on reconnect is kept by the manager"
        );
        let demoted: RedisError = (ErrorKind::ReadOnly, "READONLY").into();
        assert!(
            super::should_replace(&demoted, 0),
            "after a failover the old primary takes no write"
        );
        let timed_out: RedisError = std::io::Error::new(std::io::ErrorKind::TimedOut, "t").into();
        assert!(super::should_replace(&timed_out, 0));
    }

    /// What a call that opens a Redis connection without our timeouts looks
    /// like. Prefixes and fragments rather than whole names, so a variant
    /// (`_with_timeouts`, `_async_std_`, a `_manager_with_backoff`) is caught
    /// without being listed. This file is the one place allowed to use them.
    const UNBOUNDED_CALLS: &[&str] = &[
        "get_multiplexed_",
        "create_multiplexed_",
        "get_async_connection",
        "get_async_std_connection",
        "get_tokio_connection",
        "connection_manager",
        "ConnectionManager",
        "get_async_pubsub",
        "get_async_monitor",
        "get_connection(",
        "get_connection_with_timeout",
    ];

    /// Every `redis::Client` method that opens a connection, at the locked
    /// version (0.27.6, `src/client.rs`). Kept by hand: when the crate is
    /// upgraded, compare this with the new `Client` and add what is new.
    const CLIENT_CONNECTION_METHODS: &[&str] = &[
        "get_connection",
        "get_connection_with_timeout",
        "get_async_connection",
        "get_tokio_connection",
        "get_async_std_connection",
        "get_multiplexed_async_connection",
        "get_multiplexed_async_connection_with_timeouts",
        "get_multiplexed_async_connection_with_config",
        "get_multiplexed_tokio_connection_with_response_timeouts",
        "get_multiplexed_tokio_connection",
        "get_multiplexed_async_std_connection_with_timeouts",
        "get_multiplexed_async_std_connection",
        "create_multiplexed_tokio_connection_with_response_timeout",
        "create_multiplexed_tokio_connection",
        "create_multiplexed_async_std_connection_with_response_timeout",
        "create_multiplexed_async_std_connection",
        "get_tokio_connection_manager",
        "get_connection_manager",
        "get_tokio_connection_manager_with_backoff",
        "get_tokio_connection_manager_with_backoff_and_timeouts",
        "get_connection_manager_with_backoff_and_timeouts",
        "get_connection_manager_with_config",
        "get_connection_manager_with_backoff",
        "get_async_pubsub",
        "get_async_monitor",
    ];

    /// The guard below is only as good as its patterns: each way the locked
    /// crate offers to open a connection, written as a call, must match one.
    #[test]
    fn the_guard_catches_every_way_the_redis_client_opens_a_connection() {
        let missed: Vec<&str> = CLIENT_CONNECTION_METHODS
            .iter()
            .copied()
            .filter(|method| {
                let call = format!("client.{method}().await");
                !UNBOUNDED_CALLS.iter().any(|pattern| call.contains(pattern))
            })
            .collect();
        assert!(
            missed.is_empty(),
            "the guard would let these through unbounded: {missed:?}"
        );
    }

    fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// Every async Redis connection the kernel builds goes through
    /// [`super::BoundedRedis`]. A grep over the kernel's own sources, tests included:
    /// a bare call anywhere is one more await that can hang for ever.
    #[test]
    fn every_kernel_redis_connection_goes_through_the_bounded_constructor() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let this = src.join("redis_conn.rs");
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        assert!(
            files.len() > 50,
            "the walk found only {} files",
            files.len()
        );

        let mut offenders = Vec::new();
        for file in files.iter().filter(|f| **f != this) {
            let text = std::fs::read_to_string(file).unwrap();
            for (n, line) in text.lines().enumerate() {
                for call in UNBOUNDED_CALLS {
                    if line.contains(call) {
                        offenders.push(format!("{}:{}: {}", file.display(), n + 1, line.trim()));
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "these open a Redis connection with no timeout; use \
             `redis_conn::BoundedRedis` instead:\n{}",
            offenders.join("\n")
        );
    }
}
