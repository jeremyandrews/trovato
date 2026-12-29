//! One turn at a plugin's `plugin_status` row, across every test process on
//! the database.
//!
//! An app reads which plugins are enabled once, as it is built. A test file
//! that needs a plugin enables its row and then builds its app; most switch
//! the row off again afterwards, so no other target loads the plugin. When
//! another process (the flake gate's second lane, another target of a CI
//! shard) switches the row off between those two steps, the app starts without
//! the plugin and answers its tools and routes with 404 (issues 885 and 886).
//!
//! So both sides take the plugin's turn: [`in_plugin_status_turns`] around the enabling
//! and the build, [`switch_plugins_off`] for the switching off. The turn is a
//! [`crate::SiteLock`] named `plugin:<plugin>:status`, one name for a plugin in
//! every file: a file that declares a lock of that name itself meets the turns
//! taken here.
//!
//! # Order
//!
//! Turns are taken in this order everywhere, so no two processes wait for each
//! other: a lock a test holds for its whole length first, then the plugins'
//! turns, sorted by name (these functions sort them), then any lock a build
//! takes for itself (`boot_with_plugins_enabled` takes one: a caller whose plugin
//! another target enables without it wraps the call in the plugin's turn, or that
//! target takes the boot lock itself).
//!
//! A file that enables many plugins at once takes a database of its own
//! instead ([`crate::migrated_db`]): each turn holds a connection.
//!
//! The types are written with their paths, not imported: the flake gate reads
//! a changed `use` here as a change to every helper that uses the name. The
//! alias and the long names are there for the same reason: it follows a changed
//! item by its name, and reads `&'static crate::SiteLock` as an item `crate`.

/// The lock behind a plugin's status turn.
pub type PluginStatusLock = crate::SiteLock;

/// The lock on `plugin`'s status row, for a test that holds it for its whole
/// length (`plugin_status_turn(PLUGIN).hold().await`). The same lock for the same
/// name, whoever asks.
pub fn plugin_status_turn(plugin: &str) -> &'static PluginStatusLock {
    static LOCKS: std::sync::Mutex<std::collections::BTreeMap<String, &'static PluginStatusLock>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    let name = format!("plugin:{plugin}:status");
    let mut locks = LOCKS.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(lock) = locks.get(&name) {
        return lock;
    }
    // Leaked on purpose: a lock lives as long as the process, one a plugin.
    let lock: &'static PluginStatusLock = Box::leak(Box::new(crate::SiteLock::new(Box::leak(
        name.clone().into_boxed_str(),
    ))));
    locks.insert(name, lock);
    lock
}

/// Run `body`, which enables `plugins` and builds the app that loads them,
/// while no other test process changes their status rows.
///
/// # Panics
///
/// As [`crate::SiteLock::hold_while`].
pub async fn in_plugin_status_turns<'a, T: Send + 'a>(
    plugins: &[&str],
    body: impl std::future::Future<Output = T> + Send + 'a,
) -> T {
    let names: std::collections::BTreeSet<&str> = plugins.iter().copied().collect();
    let mut turn: std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>> =
        Box::pin(body);
    // The last one wrapped is the first one taken.
    for name in names.into_iter().rev() {
        turn = Box::pin(plugin_status_turn(name).hold_while(turn));
    }
    turn.await
}

/// [`in_plugin_status_turns`], and put each plugin's status back as it was
/// before `body` enabled it, inside the same turns: a row `body` made is
/// removed. The app keeps what it loaded, so its tests need no cleanup of the
/// rows, and no process ever reads another's change as the status to restore.
///
/// # Panics
///
/// When a turn cannot be taken, or a row cannot be read or put back.
pub async fn in_plugin_status_turns_put_back<'a, T: Send + 'a>(
    plugins: &'a [&'a str],
    body: impl std::future::Future<Output = T> + Send + 'a,
) -> T {
    in_plugin_status_turns(plugins, async move {
        // The turns are held, and holding one migrates the database.
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("connect to read the plugins' status");
        let mut before: Vec<(&str, Option<i16>)> = Vec::new();
        for plugin in plugins {
            let status = sqlx::query_scalar("SELECT status FROM plugin_status WHERE name = $1")
                .bind(plugin)
                .fetch_optional(&pool)
                .await
                .unwrap_or_else(|e| panic!("read the status of '{plugin}': {e}"));
            before.push((plugin, status));
        }
        let out = body.await;
        for (plugin, status) in before {
            let put_back = match status {
                Some(status) => sqlx::query("UPDATE plugin_status SET status = $1 WHERE name = $2")
                    .bind(status)
                    .bind(plugin),
                None => sqlx::query("DELETE FROM plugin_status WHERE name = $1").bind(plugin),
            };
            put_back
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("put the status of '{plugin}' back: {e}"));
        }
        pool.close().await;
        out
    })
    .await
}

/// The advisory key `boot_with_plugins_enabled` takes, for a target whose
/// plugin other targets enable only through it. `site_lock_test` checks that
/// the two are one number.
pub const PLUGIN_BOOT_ADVISORY_KEY: i64 = 0x0040_0000_0001;

/// Switch `plugins` off in the database, so no app built later loads them,
/// waiting for every build that is loading one of them. An app already built
/// keeps what it loaded.
///
/// Holds each turn shared: files that only switch a plugin off do not wait for
/// each other.
///
/// # Panics
///
/// When a turn cannot be taken or the update fails.
pub async fn switch_plugins_off(db: &sqlx::PgPool, plugins: &[&str]) {
    for plugin in plugins {
        plugin_status_turn(plugin)
            .hold_shared_while(async {
                sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
                    .bind(plugin)
                    .execute(db)
                    .await
                    .unwrap_or_else(|e| panic!("switch '{plugin}' off: {e}"));
            })
            .await;
    }
}
