//! Database connection pool management.

use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgPool, PgPoolOptions};

use crate::config::Config;

// Embed migrations at compile time
static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The kernel migrations this binary embeds.
pub fn migrator() -> &'static Migrator {
    &MIGRATOR
}

/// Create a PostgreSQL connection pool.
///
/// Configures idle timeout, max lifetime, and acquire timeout to prevent
/// stale connections from causing hangs after periods of inactivity.
pub async fn create_pool(config: &Config) -> Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(config.database_max_connections)
        .idle_timeout(Duration::from_secs(10 * 60))
        .max_lifetime(Duration::from_secs(30 * 60))
        .acquire_timeout(Duration::from_secs(5))
        .test_before_acquire(true)
        .connect(&config.database_url)
        .await
        .context("failed to connect to PostgreSQL")?;

    Ok(pool)
}

/// Run the kernel's pending migrations, under the migration lock.
///
/// Accepts applied migrations this binary does not know unless one is marked
/// incompatible (`crate::migrate::run_kernel`), so an older binary starts on a
/// schema a newer release migrated. Refuses a schema more than one release
/// behind, as `trovato migrate` does (`crate::release`).
pub async fn run_migrations(pool: &PgPool) -> Result<()> {
    let mut lock = crate::migrate::MigrationLock::acquire(pool).await?;
    let schema = crate::release::of_schema(lock.conn()).await?;
    crate::release::check_at_start(schema.as_deref())?;
    lock.set_policy(crate::migrate::Policy::default()).await?;
    crate::migrate::run_kernel(&mut lock, &MIGRATOR)
        .await
        .context("failed to run database migrations")?;
    lock.release().await
}

/// How often a wait for a session's advisory lock asks again.
const ADVISORY_POLL: Duration = Duration::from_millis(100);

/// Take the advisory lock of `name` for the session of `conn`, waiting for
/// whoever holds it. Closing the connection gives it back.
///
/// It asks again and again and does not wait in `pg_advisory_lock`: a backend
/// blocked in a statement holds a snapshot for the whole wait, and a `CREATE
/// INDEX CONCURRENTLY` waits for every older snapshot. When whoever holds the
/// lock builds an index, as a plugin's enable does, the two would wait for each
/// other for ever, and the server cannot see it: the lock is held on another
/// connection than the one that builds. Between two asks this connection is idle.
pub(crate) async fn wait_for_advisory_lock(
    conn: &mut sqlx::PgConnection,
    name: &str,
) -> Result<(), sqlx::Error> {
    while !sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
        .bind(name)
        .fetch_one(&mut *conn)
        .await?
    {
        tokio::time::sleep(ADVISORY_POLL).await;
    }
    Ok(())
}

/// Check if the database connection is healthy.
pub async fn check_health(pool: &PgPool) -> bool {
    sqlx::query("SELECT 1").execute(pool).await.is_ok()
}
