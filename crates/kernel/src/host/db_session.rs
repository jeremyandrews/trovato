//! What a plugin's `db` calls run on: a pooled connection in a transaction of
//! its own, with the plugin's limits on rows, bytes and the wait for a lock
//! (B365).
//!
//! Rows are read as PostgreSQL sends them, one at a time, and turned into the
//! JSON the plugin gets as they come. The first one past a limit ends the
//! reading and the call: the plugin gets an error, never a shorter answer, and
//! the server's work stops with the connection.

use std::io::{self, Write};

use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::{AssertSqlSafe, Executor, PgConnection, PgPool, Postgres, Row};
use tokio_stream::StreamExt;
use tracing::warn;
use trovato_sdk::host_errors;

use crate::plugin::PluginState;
use crate::plugin::limits::ResourceLimits;

/// PostgreSQL's own ceiling for a timeout, in milliseconds.
const MAX_TIMEOUT_MS: u64 = i32::MAX as u64;

/// The database a plugin's `db` call runs on, and what the plugin may use of it.
pub(super) struct Db {
    pool: PgPool,
    plugin: String,
    limits: ResourceLimits,
}

impl Db {
    pub(super) fn new(pool: PgPool, plugin: &str, limits: ResourceLimits) -> Self {
        Self {
            pool,
            plugin: plugin.to_string(),
            limits,
        }
    }

    /// The database of the call `state` is of.
    pub(super) fn of(state: &PluginState, pool: &PgPool) -> Self {
        Self::new(pool.clone(), &state.plugin_name, state.limiter.limits())
    }

    /// This database for a statement that may return `rows` rows, or the
    /// plugin's limit where that is more.
    pub(super) fn allowing_rows(&self, rows: u64) -> Self {
        let mut limits = self.limits;
        limits.query_max_rows = limits.query_max_rows.max(rows);
        Self::new(self.pool.clone(), &self.plugin, limits)
    }

    /// Log a statement of the plugin's that the database refused. One that gave
    /// up waiting for a lock says which setting gives it longer.
    pub(super) fn log_failure(&self, what: &str, sql: &str, error: &sqlx::Error) {
        let code = error.as_database_error().and_then(|e| e.code());
        if code.as_deref() == Some("55P03") {
            warn!(
                plugin = %self.plugin,
                error = %error,
                sql,
                "{what}: it waited {} ms for a lock another transaction holds; try again later, \
                 or raise PLUGIN_LOCK_TIMEOUT_MS",
                self.limits.query_lock_timeout_ms
            );
        } else {
            warn!(plugin = %self.plugin, error = %error, sql, "{what}");
        }
    }

    /// The pool, for a read of the catalog: that waits for no table's lock and
    /// returns the kernel's own rows.
    pub(super) fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The most rows a statement needs to read to know that it returns too many.
    pub(super) fn rows_to_read(&self) -> i64 {
        i64::try_from(self.limits.query_max_rows.saturating_add(1)).unwrap_or(i64::MAX)
    }

    /// The statements that give the rest of a transaction `timeout_ms` for each
    /// of its statements and the plugin's wait for a lock.
    fn timeouts(&self, timeout_ms: u32) -> String {
        let lock_ms = self.limits.query_lock_timeout_ms.clamp(1, MAX_TIMEOUT_MS);
        format!("SET LOCAL statement_timeout = {timeout_ms}; SET LOCAL lock_timeout = {lock_ms}")
    }

    /// The most bytes one statement, or one batch, may answer.
    pub(super) fn max_bytes(&self) -> usize {
        usize::try_from(self.limits.query_max_bytes).unwrap_or(usize::MAX)
    }

    /// A connection to begin a transaction on.
    pub(super) async fn session(&self) -> Result<Session<'_>, i32> {
        let conn = self.pool.acquire().await.map_err(|e| {
            warn!(plugin = %self.plugin, error = %e, "failed to acquire DB connection for plugin statement");
            host_errors::ERR_SQL_FAILED
        })?;
        Ok(Session {
            conn,
            db: self,
            open: false,
            unread: false,
        })
    }
}

/// Whether the transaction a statement runs in may write.
///
/// `query-raw` is [`Access::ReadOnly`]; an insert's `RETURNING *` runs the
/// same row-fetching code and must stay [`Access::ReadWrite`], which is why
/// this is a parameter rather than a property of the function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    ReadOnly,
    ReadWrite,
}

/// What to keep of the rows a statement returns. Every one is counted, kept or
/// not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Keep {
    /// All of them, as a JSON array.
    All,
    /// The first, as a JSON object, or `null`.
    First,
    /// None: only how many rows the statement affected is asked for.
    Nothing,
}

/// What a statement answered.
pub(super) struct Answer {
    /// The rows [`Keep`] asked for, as JSON.
    pub(super) json: String,
    pub(super) affected: u64,
}

/// Why a statement gave no answer.
pub(super) enum Stop {
    /// The database refused it.
    Failed(sqlx::Error),
    /// It returned too much, or a row that is no JSON: the code to answer with.
    /// Logged already.
    Refused(i32),
}

impl From<sqlx::Error> for Stop {
    fn from(error: sqlx::Error) -> Self {
        Self::Failed(error)
    }
}

/// A connection in a plugin's transaction.
///
/// One that is dropped before its transaction has ended, because a limit ended
/// the reading or because the plugin's call was itself abandoned, is closed
/// rather than given back to the pool. The server rolls back. Giving it back
/// would first read, and throw away, every row still to come, or hand the next
/// caller an open transaction.
pub(super) struct Session<'d> {
    conn: PoolConnection<Postgres>,
    db: &'d Db,
    /// A transaction has begun and not ended.
    open: bool,
    /// Rows are still to come that nobody will read.
    unread: bool,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        if self.open {
            self.conn.close_on_drop();
        }
    }
}

impl Session<'_> {
    /// Begin a transaction whose every statement has `timeout_ms` to run and the
    /// plugin's wait for a lock.
    ///
    /// Both are `SET LOCAL`, so they end with the transaction. All three
    /// statements go in one message, and `BEGIN READ ONLY` is the first: the
    /// server is the authority on whether anything wrote, and there is no window
    /// in which a write would be accepted.
    pub(super) async fn begin(&mut self, access: Access, timeout_ms: u32) -> Result<(), i32> {
        let begin = match access {
            Access::ReadOnly => "BEGIN READ ONLY",
            Access::ReadWrite => "BEGIN",
        };
        self.open = true;
        let limits = self.db.timeouts(timeout_ms);
        self.conn
            .execute(AssertSqlSafe(format!("{begin}; {limits}")))
            .await
            .map_err(|e| {
                warn!(plugin = %self.db.plugin, error = %e, "failed to begin transaction for plugin statement");
                host_errors::ERR_SQL_FAILED
            })?;
        Ok(())
    }

    /// Set both timeouts again, in the transaction that is open.
    pub(super) async fn limit(&mut self, timeout_ms: u32) -> Result<(), sqlx::Error> {
        let limits = self.db.timeouts(timeout_ms);
        self.conn.execute(AssertSqlSafe(limits)).await?;
        Ok(())
    }

    /// The database this is a connection to.
    pub(super) fn db(&self) -> &Db {
        self.db
    }

    /// The connection, for a statement of the kernel's own in the transaction.
    pub(super) fn conn(&mut self) -> &mut PgConnection {
        &mut self.conn
    }

    /// Run a statement of the plugin's and read its rows, up to the plugin's
    /// limits and at most `max_bytes`.
    ///
    /// Bytes are counted twice, as PostgreSQL sent them and as the plugin gets
    /// them, and either past the limit is too many: a value the plugin sees as
    /// null can be long, and so can the names of columns that are empty.
    pub(super) async fn read(
        &mut self,
        sql: &str,
        args: PgArguments,
        keep: Keep,
        max_bytes: usize,
    ) -> Result<Answer, Stop> {
        let max_rows = self.db.limits.query_max_rows;
        let mut reader = Reader::new(keep, max_rows, max_bytes);
        let mut affected = 0;
        let refused = {
            let mut steps = self
                .conn
                .fetch_many(sqlx::query_with(AssertSqlSafe(sql), args));
            loop {
                match steps.next().await {
                    None => break None,
                    Some(step) => match step? {
                        sqlx::Either::Left(done) => affected += done.rows_affected(),
                        sqlx::Either::Right(row) => {
                            if let Err(refused) = reader.take(&row) {
                                break Some(refused);
                            }
                        }
                    },
                }
            }
        };
        let answered = match refused {
            Some(refused) => {
                self.unread = true;
                Err(refused)
            }
            None => reader.finish(),
        };
        match answered {
            Ok(json) => Ok(Answer { json, affected }),
            Err(Refusal::TooMuch(limit)) => {
                warn!(
                    plugin = %self.db.plugin,
                    %limit,
                    sql,
                    "plugin query refused: it returned too much; read a page at a time, or raise the limit"
                );
                Err(Stop::Refused(host_errors::ERR_DB_RESULT_TOO_LARGE))
            }
            Err(Refusal::NotJson) => Err(Stop::Refused(host_errors::ERR_SERIALIZE_FAILED)),
        }
    }

    /// Roll the transaction back. With rows still unread there is nothing to
    /// wait for: the connection is closed instead.
    pub(super) async fn rollback(&mut self) {
        if !self.unread && self.conn.execute("ROLLBACK").await.is_ok() {
            self.open = false;
        }
    }

    /// Commit the transaction. An error here is the write's own: a constraint
    /// checked at the commit, a lock it waited for.
    ///
    /// The session's settings go back to its own in the same message. A view or
    /// a trigger of the plugin's can call `set_config`, whose value would
    /// otherwise stay for whoever has the connection next. (A rollback undoes
    /// that by itself.) If only that part fails, the write is stored and the
    /// connection is closed.
    pub(super) async fn commit(&mut self) -> Result<(), sqlx::Error> {
        let mut committed = false;
        let mut steps = self.conn.fetch_many("COMMIT; RESET ROLE; RESET ALL");
        while let Some(step) = steps.next().await {
            match step {
                Ok(_) => committed = true,
                Err(error) if committed => {
                    warn!(plugin = %self.db.plugin, error = %error, "a connection kept a plugin's settings and is closed");
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
        drop(steps);
        self.open = false;
        Ok(())
    }
}

/// Why a [`Reader`] took no more.
enum Refusal {
    /// The limit passed, for the log.
    TooMuch(String),
    NotJson,
}

/// Rows, counted and turned into JSON as they come.
struct Reader {
    keep: Keep,
    max_rows: u64,
    max_bytes: usize,
    rows: u64,
    /// The bytes of the values PostgreSQL sent.
    sent: usize,
    out: Vec<u8>,
}

impl Reader {
    fn new(keep: Keep, max_rows: u64, max_bytes: usize) -> Self {
        Self {
            keep,
            max_rows,
            max_bytes,
            rows: 0,
            sent: 0,
            out: match keep {
                Keep::All => b"[".to_vec(),
                Keep::First | Keep::Nothing => Vec::new(),
            },
        }
    }

    fn too_many_bytes(&self) -> Refusal {
        Refusal::TooMuch(format!(
            "{} bytes (PLUGIN_LIMIT_QUERY_BYTES)",
            self.max_bytes
        ))
    }

    /// Count `row`, and keep it if it is one to keep. The values are measured
    /// where the driver holds them, before anything is copied out.
    fn take(&mut self, row: &PgRow) -> Result<(), Refusal> {
        self.rows += 1;
        if self.rows > self.max_rows {
            return Err(Refusal::TooMuch(format!(
                "{} rows (PLUGIN_LIMIT_QUERY_ROWS)",
                self.max_rows
            )));
        }
        for i in 0..row.len() {
            let sent = row
                .try_get_raw(i)
                .ok()
                .and_then(|value| value.as_bytes().ok().map(<[u8]>::len));
            self.sent = self.sent.saturating_add(sent.unwrap_or(0));
        }
        if self.sent > self.max_bytes {
            return Err(self.too_many_bytes());
        }
        // An array closes with one byte more.
        let closing = match self.keep {
            Keep::Nothing => return Ok(()),
            Keep::First if self.rows > 1 => return Ok(()),
            Keep::First => 0,
            Keep::All => 1,
        };
        let mut out = Bounded {
            max: self.max_bytes.saturating_sub(closing),
            out: &mut self.out,
        };
        let written = match (self.keep, self.rows) {
            (Keep::All, 2..) => out.write_all(b",").map_err(serde_json::Error::io),
            _ => Ok(()),
        }
        .and_then(|()| serde_json::to_writer(&mut out, &super::db::RowJson(row)));
        written.map_err(|e| {
            if e.is_io() {
                self.too_many_bytes()
            } else {
                Refusal::NotJson
            }
        })
    }

    fn finish(mut self) -> Result<String, Refusal> {
        match self.keep {
            Keep::All => self.out.push(b']'),
            Keep::First if self.rows == 0 => self.out.extend_from_slice(b"null"),
            Keep::First | Keep::Nothing => {}
        }
        String::from_utf8(self.out).map_err(|_| Refusal::NotJson)
    }
}

/// A buffer that takes no more than `max` bytes in all.
struct Bounded<'a> {
    out: &'a mut Vec<u8>,
    max: usize,
}

impl Write for Bounded<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.out.len().saturating_add(bytes.len()) > self.max {
            return Err(io::Error::other("past the limit"));
        }
        self.out.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
