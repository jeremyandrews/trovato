//! What a test asks of the server as the role that logged in.
//!
//! The role in `DATABASE_URL` is a member of an owner role and acts as it from
//! its first statement (`ALTER ROLE ... SET role`, `docker/postgres/init`), as on
//! a real site. PostgreSQL compares two things with the role that logged in,
//! though: who may read another session's statement and wait state in
//! `pg_stat_activity`, and who may end another session, which
//! `DROP DATABASE ... WITH (FORCE)` does. The owner role is not a member of the
//! login role, so it may do neither: the columns read as null and the drop fails.
//! Here a connection goes back to its login role, which may do both and has
//! every right of the owner too.

use sqlx::{AssertSqlSafe, PgConnection, PgPool};

/// Act as the role that logged in for the rest of `conn`'s session. Do not
/// create anything on it: it would belong to the login role, not the owner.
///
/// # Errors
///
/// When the connection fails.
pub async fn act_as_login_role(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SET ROLE NONE").execute(conn).await?;
    Ok(())
}

/// A connection of its own to `pool`'s database that sees what every session of
/// the tests runs and waits for (`pg_stat_activity`). The pool does not get it
/// back.
///
/// # Panics
///
/// If the pool gives no connection.
pub async fn activity_watcher(pool: &PgPool) -> PgConnection {
    let mut conn = pool
        .acquire()
        .await
        .expect("a connection to watch the others")
        .detach();
    act_as_login_role(&mut conn)
        .await
        .expect("act as the login role");
    conn
}

/// `DROP DATABASE IF EXISTS name WITH (FORCE)` on `admin`'s server, ending the
/// sessions still open in it.
///
/// # Errors
///
/// When the server refuses.
pub async fn drop_database(admin: &PgPool, name: &str) -> sqlx::Result<()> {
    let mut conn = admin.acquire().await?.detach();
    act_as_login_role(&mut conn).await?;
    force_drop(&mut conn, name).await
}

/// [`drop_database`] on a connection that acts as its login role already.
///
/// `WITH (FORCE)` is refused to a role that is no superuser while autovacuum is
/// at work in the database, because a worker belongs to nobody. A drop without it
/// ends a worker by itself, so then only the role's own sessions are ended first.
///
/// Every forced drop of a test goes through here or [`drop_database`]: a
/// statement of its own fails whenever autovacuum happens to be there.
///
/// # Errors
///
/// When the server refuses both drops.
pub async fn force_drop(conn: &mut PgConnection, name: &str) -> sqlx::Result<()> {
    let quoted = name.replace('"', "\"\"");
    let forced = sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{quoted}\" WITH (FORCE)"
    )))
    .execute(&mut *conn)
    .await;
    match forced {
        Err(sqlx::Error::Database(e)) if e.message().contains("terminate process") => {}
        done => return done.map(|_| ()),
    }
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = $1 AND usename = session_user",
    )
    .bind(name)
    .execute(&mut *conn)
    .await?;
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{quoted}\""
    )))
    .execute(conn)
    .await?;
    Ok(())
}
