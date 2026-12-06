//! Where Drupal's rows come from: a read only trait and its Postgres reader.
//!
//! The extractor only ever asks for `config` rows by name prefix, so that is
//! the whole trait. Part (f) adds a MySQL reader behind the same trait.
//!
//! # Read only, twice over
//!
//! Every connection the Postgres reader opens sets
//! `default_transaction_read_only = on`, and checks it took (a server that
//! ignored the setting would be a connection able to write). The code also
//! issues exactly one statement, a `SELECT`.

use std::str::FromStr;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};

/// One row of Drupal's `config` table (`DatabaseStorage::schemaDefinition()`:
/// primary key `collection`, `name`; `data` a serialized array).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigRow {
    /// The config object name, e.g. `node.type.article`.
    pub name: String,
    /// The PHP `serialize()` blob.
    pub data: Vec<u8>,
}

/// A read only view of a Drupal database.
#[async_trait]
pub trait Source: Send + Sync {
    /// Every row of the default collection whose name starts with one of
    /// `prefixes`, ordered by name, read as one statement so the rows are one
    /// snapshot of the source.
    async fn config_rows(&self, prefixes: &[&str]) -> Result<Vec<ConfigRow>>;

    /// The name of the database, which is the default `--site-key`.
    fn database_name(&self) -> String;
}

/// A Drupal database on PostgreSQL.
pub struct PgSource {
    pool: PgPool,
    database: String,
}

impl PgSource {
    /// Connect read only. The URL is never logged, since it may carry a
    /// password.
    pub async fn connect(url: &str) -> Result<Self> {
        let options = PgConnectOptions::from_str(url)
            .context("--source is not a valid PostgreSQL URL")?
            .options([("default_transaction_read_only", "on")]);
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .context("could not connect to the source database")?;
        let state: String = sqlx::query_scalar("SHOW default_transaction_read_only")
            .fetch_one(&pool)
            .await
            .context("could not check the session is read only")?;
        if state != "on" {
            bail!("the source database did not accept a read only session; refusing to read it");
        }
        // Ask the server, since a URL without a database connects to the
        // login role's default one.
        let database: String = sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(&pool)
            .await
            .context("could not read the source database name")?;
        Ok(Self { pool, database })
    }
}

#[async_trait]
impl Source for PgSource {
    async fn config_rows(&self, prefixes: &[&str]) -> Result<Vec<ConfigRow>> {
        let prefixes: Vec<String> = prefixes.iter().map(|p| (*p).to_string()).collect();
        let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT name::text, COALESCE(data, ''::bytea) FROM config \
             WHERE collection = '' AND EXISTS \
             (SELECT 1 FROM unnest($1::text[]) AS p WHERE starts_with(name::text, p)) ORDER BY name",
        )
        .bind(&prefixes)
        .fetch_all(&self.pool)
        .await
        .context("could not read the source config table")?;
        Ok(rows
            .into_iter()
            .map(|(name, data)| ConfigRow { name, data })
            .collect())
    }

    fn database_name(&self) -> String {
        self.database.clone()
    }
}

impl PgSource {
    /// The pool, for a test that wants to prove the session cannot write.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}
