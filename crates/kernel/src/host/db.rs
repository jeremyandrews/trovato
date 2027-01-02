//! Database host functions for WASM plugins.
//!
//! Provides both raw and structured database access. All queries use
//! JSON-encoded parameters and return JSON results.
//!
//! Structured calls (`select`/`insert`/`update`/`delete`) are confined to the
//! plugin's effective table allowlist, under the protected-table floor in
//! [`crate::plugin::db_policy`]. On a site's own host a structured call over a
//! table that holds site rows is filtered and stamped by the request's site
//! (BG54a, `docs/design/hosted-tenancy.md`, "Plugin storage per site"). Raw calls are parsed and judged as a tree by
//! [`super::sql_guard`], and `query-raw` additionally runs inside a read-only
//! transaction, which is the control that does not depend on the parser being
//! right.

use anyhow::Result;
use regex::Regex;
use sqlx::encode::{Encode, IsNull};
use sqlx::error::BoxDynError;
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgArgumentBuffer, PgArguments, PgTypeInfo};
use sqlx::{Arguments, Column, Postgres, Row, Type, TypeInfo};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};
use tracing::warn;
use trovato_sdk::host_errors;
use uuid::Uuid;
use wasmtime::Linker;

use super::db_session::{Access, Answer, Db, Keep, Session, Stop};
use super::sql_guard;
use super::sql_scope;
use super::table_shape::{self, TableShape};
use super::trace::TracedLinker;

use crate::cache::generation::CacheKind;
use crate::plugin::WasmtimeExt;

/// Maximum execution time for plugin SQL queries (5 seconds).
const PLUGIN_QUERY_TIMEOUT_MS: u32 = 5000;

use super::{read_string_from_memory, write_string_to_memory};
use crate::plugin::db_policy::TableAccess;
use crate::plugin::{DbPolicy, PluginState};

/// Regex for valid SQL identifiers (table/column names).
///
/// # Panics
///
/// Panics if the hard-coded regex literal is invalid (impossible in practice).
#[allow(clippy::expect_used)]
static VALID_IDENTIFIER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z_][a-zA-Z0-9_]*$").expect("valid regex literal"));

/// Check if SQL contains semicolons (potential multi-statement injection).
fn has_semicolons(sql: &str) -> bool {
    sql.contains(';')
}

/// A null whose type Postgres infers from the statement: sent as oid 0,
/// the unspecified type.
struct InferredNull;

impl Type<Postgres> for InferredNull {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(Oid(0))
    }
}

impl Encode<'_, Postgres> for InferredNull {
    fn encode_by_ref(
        &self,
        _buf: &mut PgArgumentBuffer,
    ) -> std::result::Result<IsNull, BoxDynError> {
        Ok(IsNull::Yes)
    }
}

/// `params` as Postgres arguments, and the name of the type each is sent as:
/// an integer that fits `int8` is `int8`, any other number `float8`, a boolean
/// `bool`, and a string, array or object text. A null is text, or
/// [`InferredNull`] where `inferred` holds its position. Whatever sends the
/// arguments sends its statement as [`typed_text`] of these names, so a value
/// is never read as the type another call sent.
fn json_arguments(
    params: &[serde_json::Value],
    inferred: &BTreeSet<usize>,
) -> std::result::Result<(PgArguments, Vec<&'static str>), i32> {
    let mut args = PgArguments::default();
    let mut kinds = Vec::with_capacity(params.len());
    for (i, param) in params.iter().enumerate() {
        let (added, kind) = match param {
            serde_json::Value::Null if inferred.contains(&i) => (args.add(InferredNull), "null"),
            serde_json::Value::Null => (args.add(Option::<String>::None), "null"),
            serde_json::Value::String(s) => (args.add(s.clone()), "text"),
            serde_json::Value::Bool(b) => (args.add(*b), "bool"),
            serde_json::Value::Number(n) => match n.as_i64() {
                Some(i) => (args.add(i), "int8"),
                None => (args.add(n.as_f64()), "float8"),
            },
            // Arrays/objects: bind as JSON text
            other => (args.add(other.to_string()), "text"),
        };
        added.map_err(|e| {
            warn!(error = %e, "plugin parameter could not be encoded");
            host_errors::ERR_SQL_FAILED
        })?;
        kinds.push(kind);
    }
    Ok((args, kinds))
}

/// The text `sql` is sent as, given the type each parameter is sent as
/// (`kinds`, from [`json_arguments`]).
///
/// The connection caches a prepared statement by its text alone, with the
/// parameter types of its first run, and reads the values of a later run with
/// the same text as those types. `int8` and `float8` are both eight bytes, so
/// 5.5 sent where 5 was first is read as an integer, with no error; an eight
/// byte string is read as a number the same way. So a statement whose
/// parameters are not all text names their types in a `/* */` comment on a
/// line of its own (the statement may end in a `--` comment), and two calls
/// that send different types never share a cached statement. A statement whose
/// parameters are all text, or that has none, keeps its bare text, unless it
/// ends in `*/` itself: then it is named too, so a plugin's text can never be
/// one the host made for other types.
fn typed_text<'a>(sql: &'a str, kinds: &[&str]) -> Cow<'a, str> {
    if kinds.iter().all(|kind| *kind == "text") && !sql.trim_end().ends_with("*/") {
        return Cow::Borrowed(sql);
    }
    // One allocation: the statement, then each name and its space.
    let names: usize = kinds.iter().map(|kind| kind.len() + 1).sum();
    let mut text = String::with_capacity(sql.len() + names + 6);
    text.push_str(sql);
    text.push_str("\n/*");
    for kind in kinds {
        text.push(' ');
        text.push_str(kind);
    }
    text.push_str(" */");
    Cow::Owned(text)
}

/// Run `sql` in a transaction of its own, left open for the caller to end, and
/// return what `keep` asks of its rows and how many it affected. An error is
/// logged and rolled back, more rows or bytes than the plugin's limits included.
///
/// A null is text wherever Postgres accepts that, so a statement that always
/// worked means what it did (`tags || $1` appends a null to a `text[]`). Where
/// it does not (`flag = $1`), the statement runs again with its nulls' types
/// left to Postgres, but for one it can infer no type for (`$2 IS NULL`).
///
/// The statement is sent as [`typed_text`]: one whose parameters are not all
/// text names each parameter's type in its text, so no value is read as the
/// type another call sent for it (5.5 after 5 as an integer's bytes, a null's
/// inferred `integer` where the next call sends an `int8`). The types settled
/// here are cached with it, and later calls with the same kinds run once.
async fn run_statement(
    session: &mut Session<'_>,
    sql: &str,
    params: &[serde_json::Value],
    access: Access,
    timeout_ms: u32,
    (keep, max_bytes): (Keep, usize),
) -> std::result::Result<Answer, i32> {
    // The protocol's limit, checked before the parameters are copied.
    if params.len() > usize::from(u16::MAX) {
        warn!(
            count = params.len(),
            "plugin statement has too many parameters"
        );
        return Err(host_errors::ERR_SQL_FAILED);
    }
    let started = std::time::Instant::now();
    let budget = std::time::Duration::from_millis(u64::from(timeout_ms));
    let mut inferred = BTreeSet::new();
    let mut may_infer = true;
    loop {
        let (args, kinds) = json_arguments(params, &inferred)?;
        let text = typed_text(sql, &kinds);
        session.begin(access, timeout_ms).await?;
        let error = match session.read(text.as_ref(), args, keep, max_bytes).await {
            Ok(answer) => return Ok(answer),
            Err(Stop::Failed(error)) => error,
            Err(Stop::Refused(code)) => {
                session.rollback().await;
                return Err(code);
            }
        };
        session.rollback().await;

        let refused = error.as_database_error();
        let retry = match refused.and_then(|e| e.code()).as_deref() {
            // datatype_mismatch, undefined_function, wrong_object_type: how
            // Postgres refuses a text parameter where another type belongs.
            Some("42804" | "42883" | "42809") if may_infer => {
                may_infer = false;
                inferred = (0..params.len()).filter(|i| params[*i].is_null()).collect();
                !inferred.is_empty()
            }
            // indeterminate_datatype names the parameter: that one stays text.
            Some("42P18") => refused
                .and_then(|e| parameter_named(e.message()))
                .is_some_and(|n| inferred.remove(&(n - 1))),
            _ => false,
        };
        if !retry || started.elapsed() >= budget {
            session
                .db()
                .log_failure("plugin statement failed", sql, &error);
            return Err(host_errors::ERR_SQL_FAILED);
        }
    }
}

/// The number of the parameter (`$2`) an error message names.
fn parameter_named(message: &str) -> Option<usize> {
    let (_, after) = message.split_once('$')?;
    let digits = after.split(|c: char| !c.is_ascii_digit()).next()?;
    digits.parse().ok().filter(|n| *n > 0)
}

/// A JSON value longer than this is given to the plugin as PostgreSQL wrote it.
/// Taken apart, a value of many small parts holds 80 times its own size.
const JSON_COPIED_FROM: usize = 64 * 1024;

/// A row as a JSON object, by its columns' types. One column at a time is
/// decoded, written and let go.
pub(super) struct RowJson<'a>(pub(super) &'a sqlx::postgres::PgRow);

impl serde::Serialize for RowJson<'_> {
    fn serialize<S: serde::Serializer>(&self, to: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = to.serialize_map(None)?;
        for col in self.0.columns() {
            // A name twice is one key, with the last column's value.
            if self.0.try_column(col.name()).map(Column::ordinal).ok() != Some(col.ordinal()) {
                continue;
            }
            match long_json(self.0, col) {
                Some(json) => map.serialize_entry(col.name(), json)?,
                None => map.serialize_entry(col.name(), &column_to_json(self.0, col))?,
            }
        }
        map.end()
    }
}

/// The text of a JSON column longer than [`JSON_COPIED_FROM`].
fn long_json<'a>(
    row: &'a sqlx::postgres::PgRow,
    col: &sqlx::postgres::PgColumn,
) -> Option<&'a serde_json::value::RawValue> {
    if !matches!(col.type_info().name(), "JSON" | "JSONB") {
        return None;
    }
    let bytes = row.try_get_raw(col.name()).ok()?.as_bytes().ok()?;
    if bytes.len() <= JSON_COPIED_FROM {
        return None;
    }
    // Binary jsonb begins with its version.
    let text = bytes.strip_prefix(&[1]).unwrap_or(bytes);
    serde_json::from_slice(text).ok()
}

/// The value of one column.
fn column_to_json(
    row: &sqlx::postgres::PgRow,
    col: &sqlx::postgres::PgColumn,
) -> serde_json::Value {
    let name = col.name();
    match col.type_info().name() {
        "BOOL" => row
            .try_get::<bool, _>(name)
            .ok()
            .map(serde_json::Value::Bool)
            .unwrap_or(serde_json::Value::Null),
        "INT2" => row
            .try_get::<i16, _>(name)
            .ok()
            .map(|v| serde_json::Value::Number(v.into()))
            .unwrap_or(serde_json::Value::Null),
        "INT4" => row
            .try_get::<i32, _>(name)
            .ok()
            .map(|v| serde_json::Value::Number(v.into()))
            .unwrap_or(serde_json::Value::Null),
        "INT8" => row
            .try_get::<i64, _>(name)
            .ok()
            .map(|v| serde_json::Value::Number(v.into()))
            .unwrap_or(serde_json::Value::Null),
        "FLOAT4" => row
            .try_get::<f32, _>(name)
            .ok()
            .and_then(|v| serde_json::Number::from_f64(f64::from(v)))
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        "FLOAT8" => row
            .try_get::<f64, _>(name)
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        "UUID" => row
            .try_get::<uuid::Uuid, _>(name)
            .ok()
            .map(|v| serde_json::Value::String(v.to_string()))
            .unwrap_or(serde_json::Value::Null),
        "JSON" | "JSONB" => row
            .try_get::<serde_json::Value, _>(name)
            .ok()
            .unwrap_or(serde_json::Value::Null),
        // TEXT, VARCHAR, CHAR, and everything else → string
        _ => row
            .try_get::<String, _>(name)
            .ok()
            .map(serde_json::Value::String)
            .unwrap_or(serde_json::Value::Null),
    }
}

/// Execute a SELECT query and return JSON results, writing to the WASM output buffer.
async fn do_query_raw(
    policy: &DbPolicy,
    db: &Db,
    sql: &str,
    params: &[serde_json::Value],
) -> std::result::Result<String, i32> {
    if has_semicolons(sql) {
        return Err(host_errors::ERR_DDL_REJECTED);
    }
    guard_raw(policy, sql, sql_guard::check_query_raw(sql, policy))?;
    let scoped = scope_raw(sql)?;
    if let std::borrow::Cow::Owned(sql) = &scoped.sql {
        // The text that runs is not the one judged above.
        guard_raw(policy, sql, sql_guard::check_query_raw(sql, policy))?;
    }
    // Judged as written; a table whose rows moved is read where they are,
    // and the item types last, as the site reads them.
    let moved = read_moved(&scoped.sql)?;
    let of_site = read_types(&moved)?;
    run_query(db, &of_site, params).await
}

/// A structured `select`: the kernel built the statement from validated
/// identifiers and `enforce_table` already judged the table against the
/// plugin's own allowlist, so the raw SQL guard (which refuses a protected
/// table whoever asks) is not asked again. That is what lets a plugin read a
/// protected table it owns (see `EXCEPTIONS`).
async fn do_query_structured(
    db: &Db,
    sql: &str,
    params: &[serde_json::Value],
) -> std::result::Result<String, i32> {
    if has_semicolons(sql) {
        return Err(host_errors::ERR_DDL_REJECTED);
    }
    run_query(db, sql, params).await
}

/// Run a read statement the caller has already judged.
async fn run_query(
    db: &Db,
    sql: &str,
    params: &[serde_json::Value],
) -> std::result::Result<String, i32> {
    // Read only from the transaction's first statement. The parser above is the
    // first control and this is the second: a write the parser somehow blessed
    // is refused by the server, which does not depend on this kernel being
    // right about PostgreSQL's grammar.
    fetch_rows(db, sql, params, Access::ReadOnly).await
}

/// Map a raw-SQL rejection onto the ABI, logging which rule refused it.
///
/// A table closed to the plugin reports as `table-not-declared`, the code a
/// structured call to the same table already returns; everything else keeps the
/// `ddl-rejected` code raw SQL has always used on refusal. Neither is new, so
/// the SDK is unchanged.
fn guard_raw(
    policy: &DbPolicy,
    sql: &str,
    outcome: std::result::Result<(), sql_guard::RawSqlReject>,
) -> std::result::Result<(), i32> {
    match outcome {
        Ok(()) => Ok(()),
        Err(reject) => {
            let closed = matches!(
                reject,
                sql_guard::RawSqlReject::ProtectedTable(_)
                    | sql_guard::RawSqlReject::ClosedTable(..)
            );
            warn!(
                plugin = policy.plugin_name(),
                denied = %reject,
                sql = sql,
                instead = closed.then_some(crate::plugin::db_policy::INSTEAD),
                "plugin raw SQL rejected"
            );
            Err(match reject {
                _ if closed => host_errors::ERR_TABLE_NOT_DECLARED,
                _ => host_errors::ERR_DDL_REJECTED,
            })
        }
    }
}

/// Execute a SQL statement that returns rows and serialize them as JSON.
///
/// Shared implementation for `do_query_raw` (after the guard, read only) and
/// `do_insert` (`RETURNING *`, read write). Runs in a transaction of its own,
/// which is what scopes its timeouts and rolls a refused write back.
async fn fetch_rows(
    db: &Db,
    sql: &str,
    params: &[serde_json::Value],
    access: Access,
) -> std::result::Result<String, i32> {
    fetch_rows_within(db, sql, params, access, PLUGIN_QUERY_TIMEOUT_MS).await
}

/// [`fetch_rows`] under a statement timeout of `timeout_ms`.
async fn fetch_rows_within(
    db: &Db,
    sql: &str,
    params: &[serde_json::Value],
    access: Access,
    timeout_ms: u32,
) -> std::result::Result<String, i32> {
    let mut session = db.session().await?;
    let keep = (Keep::All, db.max_bytes());
    let answer = run_statement(&mut session, sql, params, access, timeout_ms, keep).await?;
    session
        .commit()
        .await
        .map_err(|e| commit_failed(db, sql, &e))?;
    Ok(answer.json)
}

/// The code of a statement whose transaction did not commit: nothing it wrote
/// was stored.
fn commit_failed(db: &Db, sql: &str, error: &sqlx::Error) -> i32 {
    db.log_failure("plugin statement failed at its commit", sql, error);
    host_errors::ERR_SQL_FAILED
}

/// Execute a DML statement and return rows affected.
///
/// Wraps the statement in an explicit transaction so `SET LOCAL statement_timeout`
/// is scoped correctly. Accepts exactly one INSERT, UPDATE or DELETE and
/// nothing else — see [`super::sql_guard`] for what that excludes and why.
async fn do_execute_raw(
    policy: &DbPolicy,
    db: &Db,
    sql: &str,
    params: &[serde_json::Value],
) -> std::result::Result<u64, i32> {
    if has_semicolons(sql) {
        return Err(host_errors::ERR_DDL_REJECTED);
    }
    guard_raw(policy, sql, sql_guard::check_execute_raw(sql, policy))?;
    let scoped = scope_raw(sql)?;
    if let std::borrow::Cow::Owned(sql) = &scoped.sql {
        guard_raw(policy, sql, sql_guard::check_execute_raw(sql, policy))?;
    }
    let stamped = scoped
        .site
        .filter(|_| !scoped.stamped.is_empty())
        .map(|site| (site, scoped.stamped.as_slice()));
    let moved = read_moved(&scoped.sql)?;
    let of_site = read_types(&moved)?;
    run_execute_checked(db, &of_site, params, stamped).await
}

/// The structured write counterpart of `do_query_structured`.
async fn do_execute_structured(
    db: &Db,
    sql: &str,
    params: &[serde_json::Value],
) -> std::result::Result<u64, i32> {
    if has_semicolons(sql) {
        return Err(host_errors::ERR_DDL_REJECTED);
    }
    run_execute(db, sql, params).await
}

/// Run a write statement the caller has already judged.
async fn run_execute(
    db: &Db,
    sql: &str,
    params: &[serde_json::Value],
) -> std::result::Result<u64, i32> {
    run_execute_checked(db, sql, params, None).await
}

/// [`run_execute`], and when `stamped` names a site and the trigger stamped
/// tables the statement writes, a check before it commits that no row it
/// wrote landed on another site: a trigger stores the site of the item a row
/// names, whatever the statement says, so a write naming another site's item
/// is rolled back and refused with `item-access-denied`.
async fn run_execute_checked(
    db: &Db,
    sql: &str,
    params: &[serde_json::Value],
    stamped: Option<(Uuid, &[&'static str])>,
) -> std::result::Result<u64, i32> {
    let mut session = db.session().await?;
    let answer = run_statement(
        &mut session,
        sql,
        params,
        Access::ReadWrite,
        PLUGIN_QUERY_TIMEOUT_MS,
        (Keep::Nothing, db.max_bytes()),
    )
    .await?;

    if let Some((site, tables)) = stamped {
        for table in tables {
            let Some(check) = stamped_check_sql(table) else {
                session.rollback().await;
                return Err(host_errors::ERR_SQL_FAILED);
            };
            let landed_elsewhere = sqlx::query_scalar::<_, bool>(check)
                .bind(site)
                .fetch_one(session.conn())
                .await;
            match landed_elsewhere {
                Ok(false) => {}
                Ok(true) => {
                    warn!(
                        table = *table,
                        sql = sql,
                        "plugin raw write refused on a site host: it wrote a row of another site"
                    );
                    session.rollback().await;
                    return Err(host_errors::ERR_ITEM_ACCESS_DENIED);
                }
                Err(e) => {
                    warn!(error = %e, table = *table, "could not check where a raw write landed");
                    session.rollback().await;
                    return Err(host_errors::ERR_SQL_FAILED);
                }
            }
        }
    }

    session
        .commit()
        .await
        .map_err(|e| commit_failed(db, sql, &e))?;
    // Hand the connection back first: a reload the clear starts needs one.
    drop(session);
    clear_and_bump_tables(sql_guard::relations(sql).iter().map(String::as_str)).await;

    Ok(answer.affected)
}

/// After a plugin write has committed: clear this server's in-process cache of
/// every kind that holds rows of `tables`, awaited, and then tell the other
/// servers to clear theirs (`cache::generation::clear_then_bump`). The plugin's
/// next read, or the redirect it answers with, finds the new row here. A reload
/// that fails is logged and left to the watcher's retry; until then this server
/// may still serve what it held before.
async fn clear_and_bump_tables<'a>(tables: impl IntoIterator<Item = &'a str>) {
    let mut kinds: Vec<CacheKind> = tables
        .into_iter()
        .filter_map(CacheKind::for_table)
        .collect();
    // A write of an address leads the link items written with it somewhere else.
    if kinds.contains(&CacheKind::Menus) {
        kinds.push(CacheKind::Items);
    }
    // Two tables of one kind are one bump.
    kinds.sort_by_key(|kind| kind.as_str());
    kinds.dedup();
    if !kinds.is_empty() {
        crate::cache::generation::clear_then_bump(&kinds).await;
    }
}

/// Reject a structured call whose target table is outside the plugin's effective
/// allowlist (WASM-2 / D-19). Logs the declarative `table-not-declared` detail
/// and maps to the numeric ABI code. What a call may reach on a site's host is
/// decided after this, by [`scoping_for`].
fn enforce_table(
    policy: &DbPolicy,
    table: &str,
    access: TableAccess,
) -> std::result::Result<(), i32> {
    policy.check_access(table, access).map_err(|msg| {
        let instead = policy
            .is_closed(table, access)
            .then_some(crate::plugin::db_policy::INSTEAD);
        warn!(denied = ?msg, instead, "plugin db call rejected: table outside allowlist");
        host_errors::ERR_TABLE_NOT_DECLARED
    })
}

/// A raw statement as it will run: scoped to the site on a site host; off one
/// unchanged, but for the categories it names, which are the main site's.
///
/// On a site's own host in `host` resolution mode, `sql` is rewritten by
/// [`sql_scope::scope`] so it reads only that site's rows and writes only that
/// site; a statement whose shape cannot be scoped is refused with
/// `table-not-declared`, the code a refused table has always returned (the SDK
/// is unchanged), and logged with the statement and the reason. It never runs
/// unscoped. Outside a `host` mode request, and on the network host, a statement
/// that names no category is returned byte for byte
/// ([`sql_scope::scope_categories`]).
fn scope_raw(sql: &str) -> std::result::Result<ScopedRaw<'_>, i32> {
    let refuse = |reason: sql_scope::ScopeRefusal| {
        warn!(sql = sql, reason = %reason, "plugin raw SQL refused: it cannot be scoped to the site");
        host_errors::ERR_TABLE_NOT_DECLARED
    };
    let Some(site) = crate::tenant_scope::site_host_tenant() else {
        let categories = sql_scope::scope_categories(sql, crate::tenant_scope::write_tenant());
        return Ok(ScopedRaw {
            sql: match categories.map_err(refuse)? {
                sql_scope::Scoped::Unchanged => std::borrow::Cow::Borrowed(sql),
                sql_scope::Scoped::Rewritten { sql, .. } => std::borrow::Cow::Owned(sql),
            },
            stamped: Vec::new(),
            site: None,
        });
    };
    match sql_scope::scope(sql, site).map_err(refuse)? {
        sql_scope::Scoped::Unchanged => Ok(ScopedRaw {
            sql: std::borrow::Cow::Borrowed(sql),
            stamped: Vec::new(),
            site: Some(site),
        }),
        sql_scope::Scoped::Rewritten {
            sql: scoped,
            stamped,
        } => Ok(ScopedRaw {
            sql: std::borrow::Cow::Owned(scoped),
            stamped,
            site: Some(site),
        }),
    }
}

/// `sql`, judged already, with a table whose rows moved read where they are
/// ([`sql_guard::moved_relations`]).
fn read_moved(sql: &str) -> std::result::Result<std::borrow::Cow<'_, str>, i32> {
    sql_guard::moved_relations(sql).map_err(|reason| {
        warn!(sql = sql, reason = %reason, "plugin raw SQL refused: the tags it reads cannot be read where they are");
        host_errors::ERR_TABLE_NOT_DECLARED
    })
}

/// `sql`, judged already, with the item types it reads the request's site's
/// ([`sql_scope::read_types_of`]). The last thing done to it: a plugin may not
/// call the function the kernel puts there, which answers for any site.
fn read_types(sql: &str) -> std::result::Result<std::borrow::Cow<'_, str>, i32> {
    match sql_scope::read_types_of(sql, crate::tenant_scope::write_tenant()) {
        Ok(Some(of_site)) => Ok(std::borrow::Cow::Owned(of_site)),
        Ok(None) => Ok(std::borrow::Cow::Borrowed(sql)),
        Err(reason) => {
            warn!(sql = sql, reason = %reason, "plugin raw SQL refused: its item types cannot be the site's");
            Err(host_errors::ERR_TABLE_NOT_DECLARED)
        }
    }
}

/// What [`scope_raw`] decided: the text to run, and what to check after a
/// write.
struct ScopedRaw<'a> {
    sql: std::borrow::Cow<'a, str>,
    /// Trigger stamped tables the statement writes.
    stamped: Vec<&'static str>,
    /// The site the statement was scoped to, `None` off a site host.
    site: Option<uuid::Uuid>,
}

/// The statement that asks whether the statement just run wrote a row of
/// another site to a trigger stamped table (`$1` is the site): a row this
/// transaction wrote carries its transaction id in `xmin`. One literal per
/// table of [`crate::tenant_scope::PLUGIN_SITE_TABLES`], never built from
/// plugin input.
fn stamped_check_sql(table: &str) -> Option<&'static str> {
    Some(match table {
        "book_page" => {
            "SELECT EXISTS (SELECT 1 FROM book_page WHERE tenant_id <> $1 AND xmin::text = (txid_current() % 4294967296)::text)"
        }
        "editing_lock" => {
            "SELECT EXISTS (SELECT 1 FROM editing_lock WHERE tenant_id <> $1 AND xmin::text = (txid_current() % 4294967296)::text)"
        }
        "doc_ingest_status" => {
            "SELECT EXISTS (SELECT 1 FROM doc_ingest_status WHERE tenant_id <> $1 AND xmin::text = (txid_current() % 4294967296)::text)"
        }
        _ => return None,
    })
}

/// Build and execute a structured SELECT query.
async fn do_select(
    policy: &DbPolicy,
    db: &Db,
    query_json: &str,
) -> std::result::Result<String, i32> {
    let query: SelectQuery =
        serde_json::from_str(query_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    // WASM-2 allowlist gate (before any pool work).
    checked_table(policy, &query.table, TableAccess::Read)?;
    let texts = query
        .where_clause
        .as_ref()
        .is_some_and(|w| w.values().any(binds_as_text));
    let ctx = context(policy, db, &query.table, TableAccess::Read, texts, false).await?;
    let mut stmt = select_stmt(policy, query_json, &ctx)?;
    bound_rows(&mut stmt, query.limit, db.rows_to_read());
    do_query_structured(db, &stmt.sql, &stmt.params).await
}

/// Have a select read at most `most` rows, one more than its plugin may be
/// given: that one says there are too many, and the database reads no further.
/// `asked` is the plugin's own limit, the statement's last parameter.
fn bound_rows(stmt: &mut Stmt, asked: Option<i64>, most: i64) {
    match asked {
        None => stmt.sql.push_str(&format!(" LIMIT {most}")),
        Some(asked) if asked > most => {
            if let Some(limit) = stmt.params.last_mut() {
                *limit = serde_json::json!(most);
            }
        }
        Some(_) => {}
    }
}

/// A structured SELECT: the columns, `where` as equality on each key, the
/// order and the limit, and on a site host the site's rows only.
fn select_stmt(policy: &DbPolicy, query_json: &str, ctx: &Ctx) -> std::result::Result<Stmt, i32> {
    let query: SelectQuery =
        serde_json::from_str(query_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    checked_table(policy, &query.table, TableAccess::Read)?;

    // Build column list
    let columns = if query.columns.is_empty() || query.columns.iter().any(|c| c == "*") {
        "*".to_string()
    } else {
        for col in &query.columns {
            if !VALID_IDENTIFIER.is_match(col) {
                return Err(host_errors::ERR_INVALID_IDENTIFIER);
            }
        }
        query.columns.join(", ")
    };

    // The item types as the site reads them, and a table whose rows moved
    // where they are, as raw SQL reads both.
    let from = sql_scope::types_table(&query.table, crate::tenant_scope::write_tenant())
        .unwrap_or_else(|| {
            let table = query.table.to_ascii_lowercase();
            match crate::gather::joinable::sql_table(&table) {
                read if read == table => query.table.clone(),
                read => format!("{read} AS {table}"),
            }
        });
    let mut sql = format!("SELECT {columns} FROM {from}");
    let mut params: Vec<serde_json::Value> = Vec::new();

    // WHERE clause
    let mut conditions = Vec::new();
    if let Some(where_map) = query.where_clause {
        for (col, val) in where_map {
            if !VALID_IDENTIFIER.is_match(&col) {
                return Err(host_errors::ERR_INVALID_IDENTIFIER);
            }
            let hole = ctx.hole(&col, params.len() + 1, &val);
            conditions.push(format!("{col} = {hole}"));
            params.push(val);
        }
    }
    if let Some(site) = ctx.read_filter() {
        conditions.push(site);
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }

    // ORDER BY
    if let Some(ref orders) = query.order {
        let mut order_parts = Vec::new();
        for o in orders {
            if !VALID_IDENTIFIER.is_match(&o.column) {
                return Err(host_errors::ERR_INVALID_IDENTIFIER);
            }
            let dir = if o.direction.eq_ignore_ascii_case("desc") {
                "DESC"
            } else {
                "ASC"
            };
            order_parts.push(format!("{} {dir}", o.column));
        }
        if !order_parts.is_empty() {
            sql.push_str(" ORDER BY ");
            sql.push_str(&order_parts.join(", "));
        }
    }

    // LIMIT
    if let Some(limit) = query.limit {
        sql.push_str(&format!(" LIMIT ${}", params.len() + 1));
        params.push(serde_json::json!(limit));
    }

    Ok(Stmt {
        sql,
        params,
        table: query.table,
    })
}

/// The most results one similarity search may return. Each row is about 54
/// bytes and the SDK sizes its output buffer from the request's `limit`, so
/// this bounds the answer at a few MiB, inside a plugin's memory limit.
const SIMILARITY_MAX_LIMIT: u32 = crate::gather::ranked::CANDIDATE_POOL_MAX;

/// How long a similarity search may run. A scan of a large embedding table with
/// no index takes longer than an ordinary plugin query is allowed.
const SIMILARITY_TIMEOUT_MS: u32 = 30_000;

/// The most dimensions a query vector may have (pgvector's own ceiling).
const SIMILARITY_MAX_DIMENSIONS: usize = 16_000;

/// What `similarity-search` takes.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SimilarityRequest {
    /// An embedding table the plugin owns.
    table: String,
    /// The query vector.
    vector: Vec<f32>,
    /// Only embeddings made by this model are ranked.
    model: String,
    /// How many results at most.
    limit: u32,
    /// Rank every site's items; honoured on the network host only.
    #[serde(default)]
    network_wide: bool,
}

/// A cosine distance search over an embedding table the plugin owns.
///
/// The table must pass the plugin's allowlist and the protected floor, as every
/// structured call does, and must have the columns `item_id`,
/// `model`, `embedding` and `tenant_id`; no other column is read. Everything a
/// request supplies is a bound parameter. The site scope is applied here, not
/// by the plugin: a request on a site's host ranks that site's items only, and
/// only a network wide search on the network host spans every site. The site
/// scoping of [`scoping_for`] is not asked of the semantic provider (it
/// exists because plugin SQL names no site, and this statement always does).
/// The call answers that one plugin only; any other is refused whatever tables
/// it declares.
async fn do_similarity_search(
    policy: &DbPolicy,
    db: &Db,
    request_json: &str,
) -> std::result::Result<String, i32> {
    let request: SimilarityRequest =
        serde_json::from_str(request_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    if !VALID_IDENTIFIER.is_match(&request.table) {
        return Err(host_errors::ERR_INVALID_IDENTIFIER);
    }
    authorize_semantic_table(policy, &request.table, TableAccess::Read)?;
    if request.vector.is_empty()
        || request.vector.len() > SIMILARITY_MAX_DIMENSIONS
        || request.vector.iter().any(|f| !f.is_finite())
        || request.limit == 0
        || request.limit > SIMILARITY_MAX_LIMIT
    {
        return Err(host_errors::ERR_PARAM_DESERIALIZE);
    }
    let literal = vector_literal(&request.vector);
    let tenant = crate::tenant_scope::current()
        .filter(|scope| !(request.network_wide && scope.network_host))
        .map(|scope| scope.tenant);

    let table = &request.table;
    let mut params = vec![
        serde_json::Value::String(literal),
        serde_json::Value::String(request.model),
    ];
    let mut filter = String::new();
    if let Some(tenant) = tenant {
        params.push(serde_json::Value::String(tenant.to_string()));
        filter = " AND tenant_id = $3::uuid".to_string();
    }
    let limit_slot = params.len() + 1;
    params.push(serde_json::json!(request.limit));
    let sql = format!(
        "SELECT item_id \
         FROM {table} WHERE model = $2{filter} \
         ORDER BY embedding <=> $1::vector LIMIT ${limit_slot}"
    );
    // The kernel wrote this statement and has bounded `limit` above, so an
    // operator's larger candidate pool is not a plugin reading too much.
    let db = db.allowing_rows(u64::from(request.limit));
    fetch_rows_within(&db, &sql, &params, Access::ReadOnly, SIMILARITY_TIMEOUT_MS).await
}

/// Allow `table` for a vector call: it passes the plugin's allowlist and the
/// protected floor, and only the semantic provider may use it. Another plugin
/// that declares a table of the same name would get ids back that item access
/// never judged, or write rows the semantic search would rank.
fn authorize_semantic_table(
    policy: &DbPolicy,
    table: &str,
    access: TableAccess,
) -> std::result::Result<(), i32> {
    policy.check_access(table, access).map_err(|msg| {
        warn!(denied = ?msg, "plugin vector call rejected: table outside allowlist");
        host_errors::ERR_TABLE_NOT_DECLARED
    })?;
    if policy.plugin_name() != crate::gather::ranked::SEMANTIC_PROVIDER {
        warn!(
            plugin = policy.plugin_name(),
            "plugin vector call rejected: not the semantic provider"
        );
        return Err(host_errors::ERR_TABLE_NOT_DECLARED);
    }
    Ok(())
}

/// The text form of `vector` the database casts to its vector type.
fn vector_literal(vector: &[f32]) -> String {
    format!(
        "[{}]",
        vector
            .iter()
            .map(f32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// What `store-embedding` takes.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreEmbeddingRequest {
    /// An embedding table the plugin owns.
    table: String,
    /// The item the vector describes.
    item_id: uuid::Uuid,
    /// Which part of the item it describes.
    field_name: String,
    /// The model that made the vector.
    model: String,
    /// The vector.
    vector: Vec<f32>,
}

/// Store one embedding in a table the plugin owns, replacing the row of the
/// same item, field and model.
///
/// The same checks as [`do_similarity_search`]: the table passes the plugin's
/// allowlist and the protected floor, only the semantic provider may call it,
/// and every value is a bound parameter. The row's site is the item's, read
/// from the item row here, never supplied; on a site's host an item of another
/// site is not found, and nothing is written. Answers the rows written, a
/// JSON array that is empty when the item does not exist in this scope.
async fn do_store_embedding(
    policy: &DbPolicy,
    db: &Db,
    request_json: &str,
) -> std::result::Result<String, i32> {
    let request: StoreEmbeddingRequest =
        serde_json::from_str(request_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    if !VALID_IDENTIFIER.is_match(&request.table) {
        return Err(host_errors::ERR_INVALID_IDENTIFIER);
    }
    authorize_semantic_table(policy, &request.table, TableAccess::Write)?;
    if request.vector.is_empty()
        || request.vector.len() > SIMILARITY_MAX_DIMENSIONS
        || request.vector.iter().any(|f| !f.is_finite())
        || request.field_name.is_empty()
        || request.field_name.len() > 128
        || request.model.is_empty()
        || request.model.len() > 128
    {
        return Err(host_errors::ERR_PARAM_DESERIALIZE);
    }
    let literal = vector_literal(&request.vector);
    let mut params = vec![
        serde_json::Value::String(request.item_id.to_string()),
        serde_json::Value::String(request.field_name),
        serde_json::Value::String(request.model),
        serde_json::json!(request.vector.len()),
        serde_json::Value::String(literal),
    ];
    let mut filter = String::new();
    if let Some(scope) = crate::tenant_scope::current() {
        params.push(serde_json::Value::String(scope.tenant.to_string()));
        filter = " AND i.tenant_id = $6::uuid".to_string();
    }
    let table = &request.table;
    let sql = format!(
        "INSERT INTO {table} (item_id, field_name, model, dimensions, embedding, tenant_id) \
         SELECT i.id, $2, $3, $4::int, $5::vector, i.tenant_id FROM item i \
         WHERE i.id = $1::uuid{filter} \
         ON CONFLICT (item_id, field_name, model) DO UPDATE SET \
         tenant_id = EXCLUDED.tenant_id, dimensions = EXCLUDED.dimensions, \
         embedding = EXCLUDED.embedding, created_at = EXTRACT(EPOCH FROM now())::BIGINT \
         RETURNING item_id"
    );
    fetch_rows_within(db, &sql, &params, Access::ReadWrite, SIMILARITY_TIMEOUT_MS).await
}

/// One statement a structured call builds: SQL over placeholders, the values
/// they bind, and the table it writes. The single calls and `batch` both run
/// what these builders return, so what a write may say is decided in one place.
struct Stmt {
    sql: String,
    params: Vec<serde_json::Value>,
    table: String,
}

/// How a structured statement is confined to a site (BG54a).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Scoping {
    /// Not confined: off a site's host, or a table that holds no site's rows.
    #[default]
    Open,
    /// The site's rows only, and every write stores the site. `shared` when
    /// the table's `NULL` rows are the network's: read by every site, written
    /// by none.
    Site { site: Uuid, shared: bool },
}

/// What a statement builder knows besides the plugin's input: how the
/// statement is confined, and the table's shape when it was read.
#[derive(Debug, Clone, Default)]
struct Ctx {
    scoping: Scoping,
    shape: Option<Arc<TableShape>>,
}

impl Ctx {
    /// The placeholder `$n` for `value` bound to `column`: cast to the
    /// column's type when the value binds as text and the column is not text,
    /// which is the comparison or assignment PostgreSQL refuses uncast
    /// (`uuid = text`).
    fn hole(&self, column: &str, n: usize, value: &serde_json::Value) -> String {
        match self.shape.as_ref().and_then(|shape| shape.cast_for(column)) {
            Some(sql_type) if binds_as_text(value) => format!("${n}::{sql_type}"),
            _ => format!("${n}"),
        }
    }

    /// The site, when the statement is confined to one.
    fn site(&self) -> Option<Uuid> {
        match self.scoping {
            Scoping::Open => None,
            Scoping::Site { site, .. } => Some(site),
        }
    }

    /// The condition a read adds: the site's rows, and the network's where
    /// `NULL` is the network's. The site is a printed [`Uuid`], inlined as
    /// [`crate::tenant_scope::sql_filter`] inlines it.
    fn read_filter(&self) -> Option<String> {
        match self.scoping {
            Scoping::Open => None,
            Scoping::Site {
                site,
                shared: false,
            } => Some(format!("tenant_id = '{site}'::uuid")),
            Scoping::Site { site, shared: true } => {
                Some(format!("(tenant_id = '{site}'::uuid OR tenant_id IS NULL)"))
            }
        }
    }

    /// The condition a write adds: the site's own rows, never the network's.
    fn write_filter(&self) -> Option<String> {
        self.site()
            .map(|site| format!("tenant_id = '{site}'::uuid"))
    }

    /// Take `tenant_id` out of a row a plugin writes on a site host: the
    /// site is stored instead, whatever the plugin sent (logged when it sent
    /// another).
    fn unstamp(&self, table: &str, row: &mut serde_json::Map<String, serde_json::Value>) {
        let Some(site) = self.site() else {
            return;
        };
        if let Some(sent) = row.remove("tenant_id")
            && sent.as_str() != Some(site.to_string().as_str())
        {
            warn!(
                table,
                sent = %sent,
                site = %site,
                "plugin write named another tenant_id on a site host; storing the site's"
            );
        }
    }
}

/// Whether `value` binds as text (see [`json_arguments`]): a string, a
/// null, an array or an object.
fn binds_as_text(value: &serde_json::Value) -> bool {
    !matches!(
        value,
        serde_json::Value::Number(_) | serde_json::Value::Bool(_)
    )
}

/// How a structured call over `table` is confined, given the table's shape.
///
/// Off a site's own host only `category` is, to the main site, which a
/// category's machine name means there. On one, a table that holds site rows
/// ([`crate::tenant_scope::is_scoped_on_site_host`], or declared per site by
/// this plugin) is confined to the request's site, the network's `NULL` rows
/// readable where its `tenant_id` may be `NULL`. A table the kernel alone
/// writes ([`crate::tenant_scope::KERNEL_WRITTEN_TABLES`]), one that answers
/// on the network only ([`crate::tenant_scope::NETWORK_ONLY_TABLES`]), a write
/// to one a site may only read
/// ([`crate::tenant_scope::READ_ONLY_ON_A_SITE`]), and one that should be
/// scoped but has no `tenant_id`, are refused there: fail closed.
fn scoping_for(
    policy: &DbPolicy,
    table: &str,
    access: TableAccess,
    shape: Option<&Arc<TableShape>>,
) -> std::result::Result<Scoping, i32> {
    let Some(site) = crate::tenant_scope::site_host_tenant() else {
        if table.eq_ignore_ascii_case("category") {
            return Ok(Scoping::Site {
                site: crate::tenant_scope::write_tenant(),
                shared: false,
            });
        }
        return Ok(Scoping::Open);
    };
    // PostgreSQL folds an unquoted name: `Item` is `item`.
    let table = table.to_ascii_lowercase();
    let table = table.as_str();
    let refused = |why: &str| {
        warn!(table, why, "plugin db call refused on a site host");
        host_errors::ERR_TABLE_NOT_DECLARED
    };
    if crate::tenant_scope::KERNEL_WRITTEN_TABLES.contains(&table) {
        return Err(refused("the kernel alone writes it"));
    }
    if crate::tenant_scope::is_network_only_table(table) {
        return Err(refused("it answers on the network only"));
    }
    if access == TableAccess::Write && crate::tenant_scope::READ_ONLY_ON_A_SITE.contains(&table) {
        return Err(refused("a site may read it and not change it"));
    }
    if !(crate::tenant_scope::is_scoped_on_site_host(table) || policy.declares_site_table(table)) {
        return Ok(Scoping::Open);
    }
    match shape.and_then(|shape| shape.tenant()) {
        // A `NULL` site is the network's, read by every site, only on the
        // kernel's tables that say so (group types, gathers); a plugin's
        // table whose `tenant_id` may be `NULL` keeps those rows from a site.
        Some(tenant) => Ok(Scoping::Site {
            site,
            shared: tenant.nullable && crate::tenant_scope::is_refused_on_site_host(table),
        }),
        None => Err(refused("it holds site rows but has no tenant_id")),
    }
}

/// The [`Ctx`] of a structured call over `table`, reading the table's shape
/// when the statement needs it: on a site host for a table that holds site
/// rows, when a value binds as text (`texts`, for its cast), and for an
/// upsert (`upsert`, for its conflict key). Off a site host a call that
/// needs none of these reads nothing.
async fn context(
    policy: &DbPolicy,
    db: &Db,
    table: &str,
    access: TableAccess,
    texts: bool,
    upsert: bool,
) -> std::result::Result<Ctx, i32> {
    let folded = table.to_ascii_lowercase();
    let scoped_here = crate::tenant_scope::on_site_host()
        && (crate::tenant_scope::is_scoped_on_site_host(&folded)
            || crate::tenant_scope::KERNEL_WRITTEN_TABLES.contains(&folded.as_str())
            || policy.declares_site_table(&folded));
    let shape = if scoped_here || texts || upsert {
        let failed = |e: sqlx::Error| {
            warn!(error = %e, table, "plugin db call could not read the table's shape");
            host_errors::ERR_SQL_FAILED
        };
        let mut shape = table_shape::of(db.pool(), table).await.map_err(failed)?;
        if scoped_here && wants_fresh_shape(&folded, shape.as_deref()) {
            shape = table_shape::refresh(db.pool(), table)
                .await
                .map_err(failed)?;
        }
        shape
    } else {
        None
    };
    let scoping = scoping_for(policy, table, access, shape.as_ref())?;
    Ok(Ctx { scoping, shape })
}

/// Whether the kept shape of a table scoped on a site host is worth reading
/// again: a plugin's declared table with no `tenant_id` yet, which another
/// server's migration may have made per site since. A kernel table's columns
/// change only with a kernel release, so one with no `tenant_id`
/// (`group_membership_role`) is refused without asking the catalog again.
fn wants_fresh_shape(table: &str, shape: Option<&TableShape>) -> bool {
    shape.is_some_and(|shape| shape.tenant().is_none())
        && !crate::tenant_scope::is_kernel_scoped_table(table)
}

/// On a site host, refuse a write to a trigger stamped table
/// ([`crate::tenant_scope::PLUGIN_SITE_TABLES`]) that names an item the site
/// does not hold. Their triggers store each row's item's site over whatever
/// the statement stamped, so a row naming another site's item (or no item)
/// would land on another site. `values` is the row, or rows, written; with
/// `required` every row must name its item (an insert), otherwise only a row
/// that sets it is checked (an update, whose rows are the site's already).
async fn check_item_site(
    db: &Db,
    ctx: &Ctx,
    table: &str,
    values: &str,
    required: bool,
) -> std::result::Result<(), i32> {
    let Some(site) = ctx.site() else {
        return Ok(());
    };
    let Some(column) = crate::tenant_scope::plugin_site_item_column(&table.to_ascii_lowercase())
    else {
        return Ok(());
    };
    let values: serde_json::Value =
        serde_json::from_str(values).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    let rows: Vec<&serde_json::Value> = match &values {
        serde_json::Value::Array(rows) => rows.iter().collect(),
        row => vec![row],
    };
    let denied = || {
        warn!(
            table,
            "plugin db write refused on a site host: it names an item the site does not hold"
        );
        host_errors::ERR_ITEM_ACCESS_DENIED
    };
    let mut items = std::collections::BTreeSet::new();
    for row in rows {
        match row.get(column) {
            Some(serde_json::Value::String(item)) => {
                items.insert(item.to_ascii_lowercase());
            }
            None if !required => {}
            _ => return Err(denied()),
        }
    }
    if items.is_empty() {
        return Ok(());
    }
    let wanted: Vec<String> = items.into_iter().collect();
    let failed = |e: sqlx::Error| {
        db.log_failure("plugin db write could not check its items' site", table, &e);
        host_errors::ERR_SQL_FAILED
    };
    let mut session = db.session().await?;
    session
        .begin(Access::ReadOnly, PLUGIN_QUERY_TIMEOUT_MS)
        .await?;
    let held: std::result::Result<i64, sqlx::Error> =
        sqlx::query_scalar("SELECT count(*) FROM item WHERE id::text = ANY($1) AND tenant_id = $2")
            .bind(&wanted)
            .bind(site)
            .fetch_one(session.conn())
            .await;
    session.rollback().await;
    let held = held.map_err(failed)?;
    if usize::try_from(held).ok() == Some(wanted.len()) {
        Ok(())
    } else {
        Err(denied())
    }
}

/// Check `table` as every structured call does, before any pool work.
fn checked_table(
    policy: &DbPolicy,
    table: &str,
    access: TableAccess,
) -> std::result::Result<(), i32> {
    if !VALID_IDENTIFIER.is_match(table) {
        return Err(host_errors::ERR_INVALID_IDENTIFIER);
    }
    enforce_table(policy, table, access)
}

/// Parse a JSON object of columns to values, every column a valid identifier.
fn column_map(json: &str) -> std::result::Result<serde_json::Map<String, serde_json::Value>, i32> {
    let map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    if map.keys().any(|col| !VALID_IDENTIFIER.is_match(col)) {
        return Err(host_errors::ERR_INVALID_IDENTIFIER);
    }
    Ok(map)
}

/// Whether any value of a JSON object binds as text.
fn any_text(json: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(serde_json::Value::Object(map)) => map.values().any(binds_as_text),
        Ok(serde_json::Value::Array(items)) => items.iter().any(|item| match item {
            serde_json::Value::Object(map) => map.values().any(binds_as_text),
            // An array `where` condition: its value, or each of its `in` list.
            other => other.get("value").is_some_and(|value| match value {
                serde_json::Value::Array(values) => values.iter().any(binds_as_text),
                value => binds_as_text(value),
            }),
        }),
        _ => false,
    }
}

/// The columns and placeholders of one row an insert writes, `params`
/// extended with its values; on a site host the site takes `tenant_id`'s
/// place, inlined.
fn row_values(
    ctx: &Ctx,
    table: &str,
    mut row: serde_json::Map<String, serde_json::Value>,
    params: &mut Vec<serde_json::Value>,
) -> (Vec<String>, Vec<String>) {
    ctx.unstamp(table, &mut row);
    let mut columns = Vec::with_capacity(row.len() + 1);
    let mut holes = Vec::with_capacity(row.len() + 1);
    for (col, val) in row {
        holes.push(ctx.hole(&col, params.len() + 1, &val));
        columns.push(col);
        params.push(val);
    }
    if let Some(site) = ctx.site() {
        columns.push("tenant_id".to_string());
        holes.push(format!("'{site}'::uuid"));
    }
    (columns, holes)
}

/// A structured INSERT returning the row.
fn insert_stmt(
    policy: &DbPolicy,
    table: &str,
    data_json: &str,
    ctx: &Ctx,
) -> std::result::Result<Stmt, i32> {
    checked_table(policy, table, TableAccess::Write)?;
    let data = column_map(data_json)?;
    if data.is_empty() {
        return Err(host_errors::ERR_PARAM_DESERIALIZE);
    }
    let mut params = Vec::with_capacity(data.len());
    let (columns, holes) = row_values(ctx, table, data, &mut params);
    if columns.is_empty() {
        return Err(host_errors::ERR_PARAM_DESERIALIZE);
    }
    Ok(Stmt {
        sql: format!(
            "INSERT INTO {table} ({}) VALUES ({}) RETURNING *",
            columns.join(", "),
            holes.join(", ")
        ),
        params,
        table: table.to_string(),
    })
}

/// Build and execute a structured INSERT.
async fn do_insert(
    policy: &DbPolicy,
    db: &Db,
    table: &str,
    data_json: &str,
) -> std::result::Result<String, i32> {
    checked_table(policy, table, TableAccess::Write)?;
    let ctx = context(
        policy,
        db,
        table,
        TableAccess::Write,
        any_text(data_json),
        false,
    )
    .await?;
    check_item_site(db, &ctx, table, data_json, true).await?;
    let stmt = insert_stmt(policy, table, data_json, &ctx)?;
    // Bypass read-only guard since INSERT RETURNING needs row results.
    let rows = fetch_rows(db, &stmt.sql, &stmt.params, Access::ReadWrite).await?;
    clear_and_bump_tables([table]).await;
    Ok(rows)
}

/// A structured UPDATE: `set` columns to values, `add` columns to themselves
/// plus an integer (`col = col + $n`), rows chosen by `where_json`. On a site
/// host only the site's rows, and never `tenant_id` itself.
fn update_stmt(
    policy: &DbPolicy,
    table: &str,
    set_json: &str,
    add_json: &str,
    where_json: &str,
    ctx: &Ctx,
) -> std::result::Result<Stmt, i32> {
    let bad = host_errors::ERR_PARAM_DESERIALIZE;
    checked_table(policy, table, TableAccess::Write)?;
    let set = column_map(set_json)?;
    let add = column_map(add_json)?;
    if (set.is_empty() && add.is_empty())
        || add.keys().any(|col| set.contains_key(col))
        || !add.values().all(|delta| delta.is_i64())
    {
        return Err(bad);
    }
    if ctx.site().is_some() && (set.contains_key("tenant_id") || add.contains_key("tenant_id")) {
        warn!(
            table,
            "plugin update refused on a site host: it sets tenant_id"
        );
        return Err(bad);
    }

    let mut params = Vec::new();
    let mut parts = Vec::new();
    for (col, val) in set {
        let hole = ctx.hole(&col, params.len() + 1, &val);
        parts.push(format!("{col} = {hole}"));
        params.push(val);
    }
    for (col, delta) in add {
        params.push(delta);
        parts.push(format!("{col} = {col} + ${}", params.len()));
    }
    let where_sql = where_sql(where_json, &mut params, ctx)?;
    Ok(Stmt {
        sql: format!("UPDATE {table} SET {} WHERE {where_sql}", parts.join(", ")),
        params,
        table: table.to_string(),
    })
}

/// Build and execute a structured UPDATE.
async fn do_update(
    policy: &DbPolicy,
    db: &Db,
    table: &str,
    data_json: &str,
    where_json: &str,
) -> std::result::Result<u64, i32> {
    checked_table(policy, table, TableAccess::Write)?;
    let texts = any_text(data_json) || any_text(where_json);
    let ctx = context(policy, db, table, TableAccess::Write, texts, false).await?;
    check_item_site(db, &ctx, table, data_json, false).await?;
    let stmt = update_stmt(policy, table, data_json, "{}", where_json, &ctx)?;
    do_execute_structured(db, &stmt.sql, &stmt.params).await
}

/// One condition of an array `where`: `{"field", "op", "value"}`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
    field: String,
    op: String,
    #[serde(default)]
    value: serde_json::Value,
}

/// A `where` as SQL, its values appended to `params` as placeholders, and on
/// a site host the site's rows only ([`Ctx::write_filter`]).
///
/// A map means equality on each key, as it always has. An array is
/// `{"field", "op", "value"}` conditions, ANDed, with `op` one of `=`, `!=`,
/// `<`, `<=`, `>`, `>=`, `in`, `not_in`, `is_null`, `is_not_null`. Nothing that
/// could mean every row gets through: an empty `where`, an unknown op, and an
/// empty or non-scalar `in` list are [`host_errors::ERR_PARAM_DESERIALIZE`].
fn where_sql(
    where_json: &str,
    params: &mut Vec<serde_json::Value>,
    ctx: &Ctx,
) -> std::result::Result<String, i32> {
    let mut parts = where_parts(where_json, params, ctx)?;
    if let Some(site) = ctx.write_filter() {
        parts.push(site);
    }
    Ok(parts.join(" AND "))
}

/// The plugin's own conditions of [`where_sql`].
fn where_parts(
    where_json: &str,
    params: &mut Vec<serde_json::Value>,
    ctx: &Ctx,
) -> std::result::Result<Vec<String>, i32> {
    let bad = host_errors::ERR_PARAM_DESERIALIZE;
    let parsed: serde_json::Value = serde_json::from_str(where_json).map_err(|_| bad)?;
    let conditions: Vec<Condition> = match parsed {
        // A map binds each value as it always has, null included.
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                return Err(bad);
            }
            let mut parts = Vec::with_capacity(map.len());
            for (col, val) in map {
                if !VALID_IDENTIFIER.is_match(&col) {
                    return Err(host_errors::ERR_INVALID_IDENTIFIER);
                }
                let hole = ctx.hole(&col, params.len() + 1, &val);
                parts.push(format!("{col} = {hole}"));
                params.push(val);
            }
            return Ok(parts);
        }
        array @ serde_json::Value::Array(_) => serde_json::from_value(array).map_err(|_| bad)?,
        _ => return Err(bad),
    };
    if conditions.is_empty() {
        return Err(bad);
    }

    let mut parts = Vec::with_capacity(conditions.len());
    for Condition { field, op, value } in conditions {
        if !VALID_IDENTIFIER.is_match(&field) {
            return Err(host_errors::ERR_INVALID_IDENTIFIER);
        }
        let part = match op.as_str() {
            "=" | "!=" | "<" | "<=" | ">" | ">=" => {
                if !is_scalar(&value) {
                    return Err(bad);
                }
                let hole = ctx.hole(&field, params.len() + 1, &value);
                params.push(value);
                let op = if op == "!=" { "<>" } else { op.as_str() };
                format!("{field} {op} {hole}")
            }
            "in" | "not_in" => {
                let serde_json::Value::Array(values) = value else {
                    return Err(bad);
                };
                if values.is_empty() || !values.iter().all(is_scalar) {
                    return Err(bad);
                }
                let mut holes = Vec::with_capacity(values.len());
                for v in values {
                    holes.push(ctx.hole(&field, params.len() + 1, &v));
                    params.push(v);
                }
                let not = if op == "in" { "" } else { "NOT " };
                format!("{field} {not}IN ({})", holes.join(", "))
            }
            "is_null" => format!("{field} IS NULL"),
            "is_not_null" => format!("{field} IS NOT NULL"),
            _ => return Err(bad),
        };
        parts.push(part);
    }
    Ok(parts)
}

/// A value a comparison can bind: not null, not an array, not an object.
fn is_scalar(value: &serde_json::Value) -> bool {
    matches!(
        value,
        serde_json::Value::String(_) | serde_json::Value::Number(_) | serde_json::Value::Bool(_)
    )
}

/// A structured DELETE; on a site host of the site's rows only.
fn delete_stmt(
    policy: &DbPolicy,
    table: &str,
    where_json: &str,
    ctx: &Ctx,
) -> std::result::Result<Stmt, i32> {
    checked_table(policy, table, TableAccess::Write)?;
    let mut params = Vec::new();
    let where_sql = where_sql(where_json, &mut params, ctx)?;
    Ok(Stmt {
        sql: format!("DELETE FROM {table} WHERE {where_sql}"),
        params,
        table: table.to_string(),
    })
}

/// Build and execute a structured DELETE.
async fn do_delete(
    policy: &DbPolicy,
    db: &Db,
    table: &str,
    where_json: &str,
) -> std::result::Result<u64, i32> {
    checked_table(policy, table, TableAccess::Write)?;
    let ctx = context(
        policy,
        db,
        table,
        TableAccess::Write,
        any_text(where_json),
        false,
    )
    .await?;
    let stmt = delete_stmt(policy, table, where_json, &ctx)?;
    do_execute_structured(db, &stmt.sql, &stmt.params).await
}

/// `upsert`'s conflict spec: the unique columns, and the columns a conflict
/// updates (every other column of the row when absent).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Conflict {
    target: Vec<String>,
    update: Option<Vec<String>>,
}

/// A structured `INSERT ... ON CONFLICT (target) DO UPDATE ... RETURNING *`.
///
/// The row comes back either way. When the update set is empty (every column
/// is in the target) the first target column is set to itself, which changes
/// nothing and still returns the row, where `DO NOTHING` would return none.
///
/// A target that is a unique key only with `tenant_id` added (a key the
/// kernel widened on a table declared per site) gains `tenant_id`, on any
/// host. On a site host the row stores the site as an insert does, the
/// update may not name `tenant_id`, and the update reaches the site's row
/// only: a conflict with another site's or the network's row changes nothing.
fn upsert_stmt(
    policy: &DbPolicy,
    table: &str,
    data_json: &str,
    conflict_json: &str,
    ctx: &Ctx,
) -> std::result::Result<Stmt, i32> {
    let bad = host_errors::ERR_PARAM_DESERIALIZE;
    checked_table(policy, table, TableAccess::Write)?;

    let data: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(data_json).map_err(|_| bad)?;
    let conflict: Conflict = serde_json::from_str(conflict_json).map_err(|_| bad)?;
    if data.is_empty() || conflict.target.is_empty() {
        return Err(bad);
    }
    for col in data.keys() {
        if !VALID_IDENTIFIER.is_match(col) {
            return Err(host_errors::ERR_INVALID_IDENTIFIER);
        }
    }
    let update = conflict.update.unwrap_or_else(|| {
        data.keys()
            .filter(|c| {
                !conflict.target.contains(c) && !(ctx.site().is_some() && *c == "tenant_id")
            })
            .cloned()
            .collect()
    });
    // Both lists name columns of the row, so both are already checked
    // identifiers once they are found in it.
    if !conflict
        .target
        .iter()
        .chain(&update)
        .all(|c| data.contains_key(c))
    {
        return Err(bad);
    }
    if ctx.site().is_some() && update.iter().any(|c| c == "tenant_id") {
        warn!(
            table,
            "plugin upsert refused on a site host: it updates tenant_id"
        );
        return Err(bad);
    }

    let first = conflict.target[0].clone();
    let mut target = conflict.target;
    if let Some(shape) = &ctx.shape
        && !target.iter().any(|c| c == "tenant_id")
        && shape.tenant().is_some()
        && !shape.has_unique_key(target.iter().map(String::as_str))
        && shape.has_unique_key(
            target
                .iter()
                .map(String::as_str)
                .chain(std::iter::once("tenant_id")),
        )
    {
        target.insert(0, "tenant_id".to_string());
    }

    let mut params = Vec::with_capacity(data.len());
    let (columns, holes) = row_values(ctx, table, data, &mut params);
    let set: Vec<String> = if update.is_empty() {
        vec![format!("{first} = EXCLUDED.{first}")]
    } else {
        update
            .iter()
            .map(|c| format!("{c} = EXCLUDED.{c}"))
            .collect()
    };
    let guard = ctx
        .write_filter()
        .map(|site| format!(" WHERE {table}.{site}"))
        .unwrap_or_default();
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({}) ON CONFLICT ({}) DO UPDATE SET {}{guard} RETURNING *",
        columns.join(", "),
        holes.join(", "),
        target.join(", "),
        set.join(", ")
    );
    Ok(Stmt {
        sql,
        params,
        table: table.to_string(),
    })
}

/// Build and execute a structured upsert.
async fn do_upsert(
    policy: &DbPolicy,
    db: &Db,
    table: &str,
    data_json: &str,
    conflict_json: &str,
) -> std::result::Result<String, i32> {
    checked_table(policy, table, TableAccess::Write)?;
    let ctx = context(
        policy,
        db,
        table,
        TableAccess::Write,
        any_text(data_json),
        true,
    )
    .await?;
    check_item_site(db, &ctx, table, data_json, true).await?;
    let stmt = upsert_stmt(policy, table, data_json, conflict_json, &ctx)?;
    let rows = fetch_rows(db, &stmt.sql, &stmt.params, Access::ReadWrite).await?;
    clear_and_bump_tables([table]).await;
    Ok(rows)
}

/// Most ops one `batch` runs.
pub const MAX_BATCH_OPS: usize = 50;

/// One op of a `batch`. A malformed op, an unknown `op`, or a key it does not
/// take is [`host_errors::ERR_PARAM_DESERIALIZE`].
#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum BatchOp {
    Insert {
        table: String,
        data: serde_json::Value,
    },
    Update {
        table: String,
        set: Option<serde_json::Value>,
        add: Option<serde_json::Value>,
        #[serde(rename = "where")]
        where_: serde_json::Value,
        #[serde(default)]
        guard: bool,
    },
    Delete {
        table: String,
        #[serde(rename = "where")]
        where_: serde_json::Value,
        #[serde(default)]
        guard: bool,
    },
    Upsert {
        table: String,
        data: serde_json::Value,
        conflict: serde_json::Value,
    },
}

/// What a batch op answers with, and whether it must match a row.
enum OpAnswer {
    Row,
    Rows { guard: bool },
}

/// An op that passed its single call's checks, ready to run.
struct Planned {
    stmt: Stmt,
    answer: OpAnswer,
}

/// Run an op through the same builder as its single call, under the same
/// scoping.
async fn plan_op(
    policy: &DbPolicy,
    db: &Db,
    op: serde_json::Value,
) -> std::result::Result<Planned, i32> {
    let op: BatchOp = serde_json::from_value(op).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    let json_or =
        |v: Option<serde_json::Value>| v.map_or_else(|| "{}".to_string(), |v| v.to_string());
    Ok(match op {
        BatchOp::Insert { table, data } => {
            let data = data.to_string();
            checked_table(policy, &table, TableAccess::Write)?;
            let ctx = context(
                policy,
                db,
                &table,
                TableAccess::Write,
                any_text(&data),
                false,
            )
            .await?;
            check_item_site(db, &ctx, &table, &data, true).await?;
            Planned {
                stmt: insert_stmt(policy, &table, &data, &ctx)?,
                answer: OpAnswer::Row,
            }
        }
        BatchOp::Update {
            table,
            set,
            add,
            where_,
            guard,
        } => {
            let (set, add, where_) = (json_or(set), json_or(add), where_.to_string());
            checked_table(policy, &table, TableAccess::Write)?;
            let texts = any_text(&set) || any_text(&where_);
            let ctx = context(policy, db, &table, TableAccess::Write, texts, false).await?;
            check_item_site(db, &ctx, &table, &set, false).await?;
            Planned {
                stmt: update_stmt(policy, &table, &set, &add, &where_, &ctx)?,
                answer: OpAnswer::Rows { guard },
            }
        }
        BatchOp::Delete {
            table,
            where_,
            guard,
        } => {
            let where_ = where_.to_string();
            checked_table(policy, &table, TableAccess::Write)?;
            let ctx = context(
                policy,
                db,
                &table,
                TableAccess::Write,
                any_text(&where_),
                false,
            )
            .await?;
            Planned {
                stmt: delete_stmt(policy, &table, &where_, &ctx)?,
                answer: OpAnswer::Rows { guard },
            }
        }
        BatchOp::Upsert {
            table,
            data,
            conflict,
        } => {
            let (data, conflict) = (data.to_string(), conflict.to_string());
            checked_table(policy, &table, TableAccess::Write)?;
            let ctx = context(
                policy,
                db,
                &table,
                TableAccess::Write,
                any_text(&data),
                true,
            )
            .await?;
            check_item_site(db, &ctx, &table, &data, true).await?;
            Planned {
                stmt: upsert_stmt(policy, &table, &data, &conflict, &ctx)?,
                answer: OpAnswer::Row,
            }
        }
    })
}

/// The code a failed batch statement answers with: a unique or exclusion
/// violation is told apart from a broken database.
fn batch_error(db: &Db, sql: &str, error: &sqlx::Error) -> i32 {
    db.log_failure("plugin batch op failed", sql, error);
    let code = error.as_database_error().and_then(|e| e.code());
    match code.as_deref() {
        Some("23505" | "23P01") => host_errors::ERR_DB_CONSTRAINT,
        _ => host_errors::ERR_SQL_FAILED,
    }
}

/// Run the ops in order on one transaction, and answer with a JSON array of one
/// answer per op. The first failure, or a guarded op that matched no row, ends
/// it. The whole answer is held to the bytes of one statement.
async fn run_batch(
    db: &Db,
    session: &mut Session<'_>,
    plan: &[Planned],
) -> std::result::Result<String, i32> {
    let mut answers = String::from("[");
    for (i, Planned { stmt, answer }) in plan.iter().enumerate() {
        let (args, kinds) = json_arguments(&stmt.params, &BTreeSet::new())?;
        let text = typed_text(&stmt.sql, &kinds);
        let (keep, guard) = match answer {
            OpAnswer::Row => (Keep::First, false),
            OpAnswer::Rows { guard } => (Keep::Nothing, *guard),
        };
        if i > 0 {
            // Again for each op: what the one before set off, a trigger of the
            // plugin's own, may have changed them.
            session
                .limit(PLUGIN_QUERY_TIMEOUT_MS)
                .await
                .map_err(|e| batch_error(db, &stmt.sql, &e))?;
            answers.push(',');
        }
        // What is left, less the closing bracket.
        let left = db.max_bytes().saturating_sub(answers.len() + 1);
        let done = session
            .read(text.as_ref(), args, keep, left)
            .await
            .map_err(|stop| match stop {
                Stop::Failed(e) => batch_error(db, &stmt.sql, &e),
                Stop::Refused(code) => code,
            })?;
        if guard && done.affected == 0 {
            warn!(op = i, "plugin batch aborted: a guarded op matched no row");
            return Err(host_errors::ERR_DB_GUARD_UNMATCHED);
        }
        match keep {
            Keep::Nothing => answers.push_str(&format!("{{\"rows\":{}}}", done.affected)),
            _ => answers.push_str(&done.json),
        }
    }
    answers.push(']');
    Ok(answers)
}

/// Build and execute a batch: every op passes its single call's checks before
/// the transaction opens, then all run in it or none do.
///
/// Each statement keeps the single calls' timeout; the batch as a whole is
/// rolled back past three times it. Caches are cleared once, after the commit.
/// An answer that would not fit `out_max` bytes rolls the batch back
/// ([`host_errors::ERR_DB_BATCH_TOO_LARGE`]), so an error never follows a commit.
async fn do_batch(
    policy: &DbPolicy,
    db: &Db,
    ops_json: &str,
    out_max: usize,
) -> std::result::Result<String, i32> {
    let ops: Vec<serde_json::Value> =
        serde_json::from_str(ops_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    if ops.is_empty() {
        return Err(host_errors::ERR_PARAM_DESERIALIZE);
    }
    if ops.len() > MAX_BATCH_OPS {
        return Err(host_errors::ERR_DB_BATCH_TOO_LARGE);
    }
    let mut plan = Vec::with_capacity(ops.len());
    for (i, op) in ops.into_iter().enumerate() {
        plan.push(
            plan_op(policy, db, op)
                .await
                .inspect_err(|code| warn!(op = i, code, "plugin batch refused"))?,
        );
    }

    let mut session = db.session().await?;
    session
        .begin(Access::ReadWrite, PLUGIN_QUERY_TIMEOUT_MS)
        .await?;
    let budget = std::time::Duration::from_millis(u64::from(PLUGIN_QUERY_TIMEOUT_MS) * 3);
    let run = run_batch(db, &mut session, &plan);
    let answers = match tokio::time::timeout(budget, run).await {
        Ok(Ok(answers)) if answers.len() < out_max => answers,
        Ok(Ok(_)) => {
            warn!("plugin batch rolled back: its answer does not fit the output buffer");
            session.rollback().await;
            return Err(host_errors::ERR_DB_BATCH_TOO_LARGE);
        }
        Ok(Err(code)) => {
            session.rollback().await;
            return Err(code);
        }
        Err(_) => {
            warn!("plugin batch rolled back: it ran past its time budget");
            // Dropped with its statement still running, which closes it: a
            // ROLLBACK would wait for that statement to end.
            return Err(host_errors::ERR_SQL_FAILED);
        }
    };
    session
        .commit()
        .await
        .map_err(|e| batch_error(db, "COMMIT", &e))?;
    // Hand the connection back first: a reload the clear starts needs one.
    drop(session);
    clear_and_bump_tables(plan.iter().map(|p| p.stmt.table.as_str())).await;
    Ok(answers)
}

/// Most rows one `insert-many` writes.
pub const MAX_INSERT_MANY: usize = 500;

/// The most placeholders one PostgreSQL statement binds.
const MAX_BIND_PARAMS: usize = 65_535;

/// Build and execute one multi-row INSERT: every row or none.
///
/// Every row names the same columns, so the statement has one shape. Over
/// [`MAX_INSERT_MANY`] rows, or more values than one statement binds, is
/// [`host_errors::ERR_DB_BATCH_TOO_LARGE`] before anything is written.
async fn do_insert_many(
    policy: &DbPolicy,
    db: &Db,
    table: &str,
    rows_json: &str,
) -> std::result::Result<u64, i32> {
    checked_table(policy, table, TableAccess::Write)?;
    let ctx = context(
        policy,
        db,
        table,
        TableAccess::Write,
        any_text(rows_json),
        false,
    )
    .await?;
    check_item_site(db, &ctx, table, rows_json, true).await?;
    let stmt = insert_many_stmt(policy, table, rows_json, &ctx)?;
    do_execute_structured(db, &stmt.sql, &stmt.params).await
}

/// The multi-row INSERT of [`do_insert_many`]; on a site host every row
/// stores the site.
fn insert_many_stmt(
    policy: &DbPolicy,
    table: &str,
    rows_json: &str,
    ctx: &Ctx,
) -> std::result::Result<Stmt, i32> {
    let bad = host_errors::ERR_PARAM_DESERIALIZE;
    checked_table(policy, table, TableAccess::Write)?;

    let rows: Vec<serde_json::Map<String, serde_json::Value>> =
        serde_json::from_str(rows_json).map_err(|_| bad)?;
    let Some(first) = rows.first() else {
        return Err(bad);
    };
    let columns: Vec<String> = first.keys().cloned().collect();
    if rows.len() > MAX_INSERT_MANY || rows.len() * columns.len() > MAX_BIND_PARAMS {
        return Err(host_errors::ERR_DB_BATCH_TOO_LARGE);
    }
    if columns.is_empty() {
        return Err(bad);
    }
    for col in &columns {
        if !VALID_IDENTIFIER.is_match(col) {
            return Err(host_errors::ERR_INVALID_IDENTIFIER);
        }
    }

    let mut params = Vec::with_capacity(rows.len() * columns.len());
    let mut tuples = Vec::with_capacity(rows.len());
    let mut names = Vec::new();
    for row in rows {
        if row.len() != columns.len() || columns.iter().any(|col| !row.contains_key(col)) {
            return Err(bad);
        }
        // Each row in the first row's column order.
        let mut ordered = serde_json::Map::with_capacity(row.len());
        let mut row = row;
        for col in &columns {
            if let Some(value) = row.remove(col) {
                ordered.insert(col.clone(), value);
            }
        }
        let (row_columns, holes) = row_values(ctx, table, ordered, &mut params);
        if row_columns.is_empty() {
            return Err(bad);
        }
        names = row_columns;
        tuples.push(format!("({})", holes.join(", ")));
    }
    Ok(Stmt {
        sql: format!(
            "INSERT INTO {table} ({}) VALUES {}",
            names.join(", "),
            tuples.join(", ")
        ),
        params,
        table: table.to_string(),
    })
}

/// Structured SELECT query format.
#[derive(serde::Deserialize)]
struct SelectQuery {
    table: String,
    #[serde(default)]
    columns: Vec<String>,
    #[serde(rename = "where")]
    where_clause: Option<serde_json::Map<String, serde_json::Value>>,
    order: Option<Vec<OrderClause>>,
    limit: Option<i64>,
}

/// ORDER BY clause for structured queries.
#[derive(serde::Deserialize)]
struct OrderClause {
    column: String,
    #[serde(default = "default_asc")]
    direction: String,
}

fn default_asc() -> String {
    "asc".to_string()
}

/// Register database host functions.
///
/// All DB host functions use `func_wrap_async` because they need to perform
/// async database queries via sqlx.
pub fn register_db_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    // select(query_json, out) -> i32 (bytes written or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "select",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (query_ptr, query_len, out_ptr, out_max_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };

                    let Ok(query_json) =
                        read_string_from_memory(&memory, &caller, query_ptr, query_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };

                    let policy = caller.data().db_policy.clone();

                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let db = Db::of(caller.data(), &services.db);

                    match do_select(&policy, &db, &query_json).await {
                        Ok(result) => write_string_to_memory(
                            &memory,
                            &mut caller,
                            out_ptr,
                            out_max_len,
                            &result,
                        )
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    // insert(table, data_json, out) -> i32 (bytes written or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "insert",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (table_ptr, table_len, data_ptr, data_len, out_ptr, out_max_len): (
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
            )| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };

                    let Ok(table) = read_string_from_memory(&memory, &caller, table_ptr, table_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };

                    let Ok(data_json) =
                        read_string_from_memory(&memory, &caller, data_ptr, data_len)
                    else {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    };

                    let policy = caller.data().db_policy.clone();

                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let db = Db::of(caller.data(), &services.db);

                    match do_insert(&policy, &db, &table, &data_json).await {
                        Ok(result) => write_string_to_memory(
                            &memory,
                            &mut caller,
                            out_ptr,
                            out_max_len,
                            &result,
                        )
                        .unwrap_or(host_errors::ERR_PARAM3_READ),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    // update(table, data_json, where_json) -> i64 (rows affected or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "update",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (table_ptr, table_len, data_ptr, data_len, where_ptr, where_len): (
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
            )| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return i64::from(host_errors::ERR_MEMORY_MISSING);
                    };

                    let Ok(table) = read_string_from_memory(&memory, &caller, table_ptr, table_len)
                    else {
                        return i64::from(host_errors::ERR_PARAM1_READ);
                    };

                    let Ok(data_json) =
                        read_string_from_memory(&memory, &caller, data_ptr, data_len)
                    else {
                        return i64::from(host_errors::ERR_PARAM2_OR_OUTPUT);
                    };

                    let Ok(where_json) =
                        read_string_from_memory(&memory, &caller, where_ptr, where_len)
                    else {
                        return i64::from(host_errors::ERR_PARAM3_READ);
                    };

                    let policy = caller.data().db_policy.clone();

                    let Some(services) = caller.data().request.services() else {
                        return i64::from(host_errors::ERR_NO_SERVICES);
                    };
                    let db = Db::of(caller.data(), &services.db);

                    match do_update(&policy, &db, &table, &data_json, &where_json).await {
                        Ok(rows) => rows as i64,
                        Err(code) => i64::from(code),
                    }
                })
            },
        )
        .into_anyhow()?;

    // delete(table, where_json) -> i64 (rows affected or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "delete",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (table_ptr, table_len, where_ptr, where_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return i64::from(host_errors::ERR_MEMORY_MISSING);
                    };

                    let Ok(table) = read_string_from_memory(&memory, &caller, table_ptr, table_len)
                    else {
                        return i64::from(host_errors::ERR_PARAM1_READ);
                    };

                    let Ok(where_json) =
                        read_string_from_memory(&memory, &caller, where_ptr, where_len)
                    else {
                        return i64::from(host_errors::ERR_PARAM2_OR_OUTPUT);
                    };

                    let policy = caller.data().db_policy.clone();

                    let Some(services) = caller.data().request.services() else {
                        return i64::from(host_errors::ERR_NO_SERVICES);
                    };
                    let db = Db::of(caller.data(), &services.db);

                    match do_delete(&policy, &db, &table, &where_json).await {
                        Ok(rows) => rows as i64,
                        Err(code) => i64::from(code),
                    }
                })
            },
        )
        .into_anyhow()?;

    // upsert(table, data_json, conflict_json, out) -> i32 (bytes written or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "upsert",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (t_ptr, t_len, d_ptr, d_len, c_ptr, c_len, out_ptr, out_max_len): (
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
            )| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let Ok(table) = read_string_from_memory(&memory, &caller, t_ptr, t_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Ok(data) = read_string_from_memory(&memory, &caller, d_ptr, d_len) else {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    };
                    let Ok(conflict) = read_string_from_memory(&memory, &caller, c_ptr, c_len)
                    else {
                        return host_errors::ERR_PARAM3_READ;
                    };
                    let policy = caller.data().db_policy.clone();
                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let db = Db::of(caller.data(), &services.db);
                    match do_upsert(&policy, &db, &table, &data, &conflict).await {
                        Ok(result) => write_string_to_memory(
                            &memory,
                            &mut caller,
                            out_ptr,
                            out_max_len,
                            &result,
                        )
                        .unwrap_or(host_errors::ERR_PARAM3_READ),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    // insert-many(table, rows_json) -> i64 (rows inserted or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "insert-many",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (t_ptr, t_len, r_ptr, r_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return i64::from(host_errors::ERR_MEMORY_MISSING);
                    };
                    let Ok(table) = read_string_from_memory(&memory, &caller, t_ptr, t_len) else {
                        return i64::from(host_errors::ERR_PARAM1_READ);
                    };
                    let Ok(rows) = read_string_from_memory(&memory, &caller, r_ptr, r_len) else {
                        return i64::from(host_errors::ERR_PARAM2_OR_OUTPUT);
                    };
                    let policy = caller.data().db_policy.clone();
                    let Some(services) = caller.data().request.services() else {
                        return i64::from(host_errors::ERR_NO_SERVICES);
                    };
                    let db = Db::of(caller.data(), &services.db);
                    match do_insert_many(&policy, &db, &table, &rows).await {
                        Ok(n) => n as i64,
                        Err(code) => i64::from(code),
                    }
                })
            },
        )
        .into_anyhow()?;

    // batch(ops_json, out) -> i32 (bytes written or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "batch",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (ops_ptr, ops_len, out_ptr, out_max_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let Ok(ops) = read_string_from_memory(&memory, &caller, ops_ptr, ops_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let policy = caller.data().db_policy.clone();
                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let db = Db::of(caller.data(), &services.db);
                    match do_batch(
                        &policy,
                        &db,
                        &ops,
                        usize::try_from(out_max_len).unwrap_or(0),
                    )
                    .await
                    {
                        Ok(result) => write_string_to_memory(
                            &memory,
                            &mut caller,
                            out_ptr,
                            out_max_len,
                            &result,
                        )
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    // similarity-search(request_json, out) -> i32 (bytes written or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "similarity-search",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (req_ptr, req_len, out_ptr, out_max_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let Ok(request) = read_string_from_memory(&memory, &caller, req_ptr, req_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let policy = caller.data().db_policy.clone();
                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let db = Db::of(caller.data(), &services.db);
                    match do_similarity_search(&policy, &db, &request).await {
                        Ok(result) => write_string_to_memory(
                            &memory,
                            &mut caller,
                            out_ptr,
                            out_max_len,
                            &result,
                        )
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    // store-embedding(request_json, out) -> i32 (bytes written or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "store-embedding",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (req_ptr, req_len, out_ptr, out_max_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let Ok(request) = read_string_from_memory(&memory, &caller, req_ptr, req_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let policy = caller.data().db_policy.clone();
                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let db = Db::of(caller.data(), &services.db);
                    match do_store_embedding(&policy, &db, &request).await {
                        Ok(result) => write_string_to_memory(
                            &memory,
                            &mut caller,
                            out_ptr,
                            out_max_len,
                            &result,
                        )
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    // query-raw(sql, params_json, out) -> i32 (bytes written or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "query-raw",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (sql_ptr, sql_len, params_ptr, params_len, out_ptr, out_max_len): (
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
            )| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };

                    // WASM-2 raw-SQL gate (D-19 §3): query-raw requires the
                    // declared raw_sql capability. Checked before any read/pool work.
                    if let Err(msg) = caller.data().db_policy.check_raw_sql() {
                        warn!(denied = ?msg, "plugin query-raw rejected: raw_sql not declared");
                        return host_errors::ERR_RAW_SQL_NOT_DECLARED;
                    }

                    let Ok(sql) = read_string_from_memory(&memory, &caller, sql_ptr, sql_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };

                    let Ok(params_json) =
                        read_string_from_memory(&memory, &caller, params_ptr, params_len)
                    else {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    };

                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let db = Db::of(caller.data(), &services.db);

                    let params: Vec<serde_json::Value> = match serde_json::from_str(&params_json) {
                        Ok(p) => p,
                        Err(_) => return host_errors::ERR_PARAM_DESERIALIZE,
                    };

                    let policy = caller.data().db_policy.clone();
                    match do_query_raw(&policy, &db, &sql, &params).await {
                        Ok(result) => write_string_to_memory(
                            &memory,
                            &mut caller,
                            out_ptr,
                            out_max_len,
                            &result,
                        )
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    // execute-raw(sql, params_json) -> i64 (rows affected or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "execute-raw",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (sql_ptr, sql_len, params_ptr, params_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return i64::from(host_errors::ERR_MEMORY_MISSING);
                    };

                    // WASM-2 raw-SQL gate (D-19 §3): execute-raw requires the
                    // declared raw_sql capability. Checked before any read/pool work.
                    if let Err(msg) = caller.data().db_policy.check_raw_sql() {
                        warn!(denied = ?msg, "plugin execute-raw rejected: raw_sql not declared");
                        return i64::from(host_errors::ERR_RAW_SQL_NOT_DECLARED);
                    }

                    let Ok(sql) = read_string_from_memory(&memory, &caller, sql_ptr, sql_len)
                    else {
                        return i64::from(host_errors::ERR_PARAM1_READ);
                    };

                    let Ok(params_json) =
                        read_string_from_memory(&memory, &caller, params_ptr, params_len)
                    else {
                        return i64::from(host_errors::ERR_PARAM2_OR_OUTPUT);
                    };

                    let Some(services) = caller.data().request.services() else {
                        return i64::from(host_errors::ERR_NO_SERVICES);
                    };
                    let db = Db::of(caller.data(), &services.db);

                    let params: Vec<serde_json::Value> = match serde_json::from_str(&params_json) {
                        Ok(p) => p,
                        Err(_) => return i64::from(host_errors::ERR_PARAM_DESERIALIZE),
                    };

                    let policy = caller.data().db_policy.clone();
                    match do_execute_raw(&policy, &db, &sql, &params).await {
                        Ok(rows) => rows as i64,
                        Err(code) => i64::from(code),
                    }
                })
            },
        )
        .into_anyhow()?;

    // search-index-enqueue(item_ids_json) -> i64 (items queued, or an error)
    //
    // The one way a plugin tells the static search index that items changed
    // behind the item API (a raw write to `item`, `comment` or `url_alias`):
    // the ids are queued exactly as the kernel's own writers queue theirs, and
    // cron rewrites their part of the index. Queuing an id that names no item,
    // or one that is not searchable, is harmless: the drain finds nothing to
    // index and takes out whatever the index held for it. Needs only the `db`
    // interface; it reads and writes nothing but the queue.
    linker
        .func_wrap_async_traced(
            "trovato:kernel/db",
            "search-index-enqueue",
            |mut caller: wasmtime::Caller<'_, PluginState>, (ids_ptr, ids_len): (i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return i64::from(host_errors::ERR_MEMORY_MISSING);
                    };
                    let Ok(ids_json) = read_string_from_memory(&memory, &caller, ids_ptr, ids_len)
                    else {
                        return i64::from(host_errors::ERR_PARAM1_READ);
                    };
                    let ids = match parse_enqueue_ids(&ids_json) {
                        Ok(ids) => ids,
                        Err(code) => return i64::from(code),
                    };
                    let Some(services) = caller.data().request.services() else {
                        return i64::from(host_errors::ERR_NO_SERVICES);
                    };
                    let db = Db::of(caller.data(), &services.db);
                    let reason = format!("plugin:{}", caller.data().plugin_name);
                    let queued: Vec<crate::search::index_queue::Queued> = ids
                        .into_iter()
                        .map(crate::search::index_queue::Queued::upsert)
                        .collect();
                    match do_enqueue(&db, &queued, &reason).await {
                        Ok(rows) => i64::try_from(rows).unwrap_or(i64::MAX),
                        Err(code) => i64::from(code),
                    }
                })
            },
        )
        .into_anyhow()?;

    Ok(())
}

/// How long the queueing of [`crate::search::index_queue::MAX_ENQUEUE`] items
/// may run: more work than an ordinary plugin query.
const ENQUEUE_TIMEOUT_MS: u32 = 30_000;

/// Queue items for the static search index, all or none.
async fn do_enqueue(
    db: &Db,
    queued: &[crate::search::index_queue::Queued],
    reason: &str,
) -> std::result::Result<u64, i32> {
    let mut session = db.session().await?;
    session.begin(Access::ReadWrite, ENQUEUE_TIMEOUT_MS).await?;
    let done = match crate::search::index_queue::enqueue(session.conn(), queued, reason).await {
        Ok(rows) => session
            .commit()
            .await
            .map(|()| rows)
            .map_err(anyhow::Error::new),
        Err(e) => {
            session.rollback().await;
            Err(e)
        }
    };
    done.map_err(|e| {
        warn!(error = %format!("{e:#}"), plugin = reason, "search-index-enqueue failed");
        host_errors::ERR_SQL_FAILED
    })
}

/// The item ids of a `search-index-enqueue` call: a JSON array of UUID
/// strings, at most [`crate::search::index_queue::MAX_ENQUEUE`] of them.
fn parse_enqueue_ids(json: &str) -> std::result::Result<Vec<uuid::Uuid>, i32> {
    let raw: Vec<String> =
        serde_json::from_str(json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    if raw.len() > crate::search::index_queue::MAX_ENQUEUE {
        return Err(host_errors::ERR_DB_BATCH_TOO_LARGE);
    }
    raw.iter()
        .map(|id| uuid::Uuid::parse_str(id).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE))
        .collect()
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use wasmtime::Engine;

    #[test]
    fn search_index_enqueue_takes_an_array_of_item_ids() {
        let id = uuid::Uuid::now_v7();
        assert_eq!(parse_enqueue_ids(&format!("[\"{id}\"]")), Ok(vec![id]));
        assert_eq!(parse_enqueue_ids("[]"), Ok(vec![]));
        assert_eq!(
            parse_enqueue_ids("[\"not-a-uuid\"]"),
            Err(host_errors::ERR_PARAM_DESERIALIZE)
        );
        assert_eq!(
            parse_enqueue_ids("{\"id\": 1}"),
            Err(host_errors::ERR_PARAM_DESERIALIZE)
        );
        let many: Vec<String> = (0..=crate::search::index_queue::MAX_ENQUEUE)
            .map(|_| uuid::Uuid::nil().to_string())
            .collect();
        assert_eq!(
            parse_enqueue_ids(&serde_json::to_string(&many).unwrap()),
            Err(host_errors::ERR_DB_BATCH_TOO_LARGE)
        );
    }

    #[test]
    fn register_db_succeeds() {
        let config = wasmtime::Config::new();
        let engine = Engine::new(&config).unwrap();
        let mut linker: Linker<PluginState> = Linker::new(&engine);

        let result = register_db_functions(&mut linker);
        assert!(result.is_ok());
    }

    // ---- the raw-SQL guard ----
    //
    // These replace the three keyword-scanner tests (`ddl_guard_rejects_ddl`,
    // `ddl_guard_allows_dml`, `read_only_guard`), whose subject no longer
    // exists: the scanner they tested was the defect.

    /// A raw SQL plugin with `item` open to it, so that what these tests refuse
    /// is refused for its shape.
    fn item_policy() -> DbPolicy {
        DbPolicy::from_parts("probe", Vec::<String>::new(), true)
            .opening("item", TableAccess::Write)
    }

    /// The raw SQL policy of the shipped plugin `name`.
    fn raw_policy(name: &str) -> DbPolicy {
        DbPolicy::from_parts(name, Vec::<String>::new(), true)
    }

    /// The first defect the keyword scanner could not see: a statement that
    /// begins with `WITH` and writes in the middle of itself. PostgreSQL runs
    /// the `DELETE`; the old `is_read_only` saw the `WITH` and called it a read.
    #[test]
    fn query_raw_refuses_a_data_modifying_cte() {
        let err = sql_guard::check_query_raw(
            "WITH gone AS (DELETE FROM item RETURNING *) SELECT * FROM gone",
            &item_policy(),
        )
        .expect_err("a writable CTE is not a read");
        assert_eq!(err, sql_guard::RawSqlReject::WriteInsideQuery);
    }

    /// The second: PostgreSQL nests block comments and the old scanner stopped
    /// at the first `*/`, so in this statement it read `SELECT` where the
    /// server reads `DROP TABLE`. Refused on both paths now, for the plain
    /// reason that it is neither a query nor a row change.
    #[test]
    fn both_paths_refuse_the_nested_comment_statement() {
        let sql = "/* /* */ SELECT 1 */ DROP TABLE item";
        assert_eq!(
            sql_guard::check_query_raw(sql, &item_policy()).expect_err("DROP is not a read"),
            sql_guard::RawSqlReject::NotAQuery
        );
        assert_eq!(
            sql_guard::check_execute_raw(sql, &item_policy())
                .expect_err("DROP is not a row change"),
            sql_guard::RawSqlReject::NotARowChange
        );
    }

    /// `execute-raw` used to take anything whose first word was not DDL, so a
    /// plain `SET` changed the session every later kernel query on that pooled
    /// connection ran under — the statement outlives the `COMMIT` the host
    /// wraps it in.
    #[test]
    fn execute_raw_takes_only_one_row_change() {
        for refused in [
            "SET search_path TO public",
            "SET ROLE postgres",
            "RESET ALL",
            "DO $$ BEGIN PERFORM 1; END $$",
            "LOCK TABLE item",
            "COPY item FROM '/etc/passwd'",
            "COMMENT ON TABLE item IS 'x'",
            "COMMIT",
            "VACUUM item",
            "TRUNCATE item",
            "CREATE TABLE sneaky (id int)",
            "SELECT 1",
        ] {
            assert!(
                sql_guard::check_execute_raw(refused, &item_policy()).is_err(),
                "execute-raw must refuse: {refused}"
            );
        }
    }

    /// The same session change, reached through the read path: `set_config`
    /// with `is_local = false` outlives the transaction exactly as `SET` does.
    #[test]
    fn query_raw_refuses_the_session_changing_functions() {
        for refused in [
            "SELECT set_config('search_path', 'public', false)",
            "SELECT pg_advisory_lock(1)",
            "SELECT pg_read_file('/etc/passwd')",
            "SELECT pg_ls_dir('/')",
            "SELECT query_to_xml('select * from users', true, false, '')",
            "SELECT lo_import('/etc/passwd')",
            "SELECT pg_terminate_backend(1)",
        ] {
            assert!(
                sql_guard::check_query_raw(refused, &item_policy()).is_err(),
                "query-raw must refuse: {refused}"
            );
        }
    }

    /// The allowed neighbour of those: the transaction-scoped advisory lock
    /// ends with the transaction. `pg_sleep` was one once and is not.
    #[test]
    fn query_raw_allows_the_harmless_neighbour() {
        assert!(
            sql_guard::check_query_raw("SELECT pg_advisory_xact_lock(1)", &item_policy()).is_ok()
        );
        assert_eq!(
            sql_guard::check_query_raw("SELECT pg_sleep(4)", &item_policy()),
            Err(sql_guard::RawSqlReject::DeniedFunction("pg_sleep".into()))
        );
    }

    /// A read that is not quite a read: `FOR UPDATE` takes a row lock, and
    /// `SELECT ... INTO` creates a table.
    #[test]
    fn query_raw_refuses_locks_and_select_into() {
        assert_eq!(
            sql_guard::check_query_raw("SELECT * FROM item FOR UPDATE", &item_policy())
                .expect_err("lock"),
            sql_guard::RawSqlReject::RowLock
        );
        assert_eq!(
            sql_guard::check_query_raw("SELECT * INTO copied FROM item", &item_policy())
                .expect_err("into"),
            sql_guard::RawSqlReject::SelectInto
        );
    }

    /// Raw SQL was never checked against any table list, so `raw_sql = true`
    /// was a credential read. It is checked now, anywhere in the tree —
    /// including inside a CTE, which is where a table name hides best.
    #[test]
    fn raw_sql_refuses_protected_tables_anywhere_in_the_tree() {
        for refused in [
            "SELECT * FROM users",
            "SELECT * FROM public.users",
            "WITH u AS (SELECT * FROM users) SELECT * FROM u",
            "SELECT * FROM item JOIN user_roles ON true",
            "SELECT value FROM site_config WHERE key = $1",
            "SELECT (SELECT count(*) FROM api_tokens) AS n",
        ] {
            assert!(
                matches!(
                    sql_guard::check_query_raw(refused, &item_policy()),
                    Err(sql_guard::RawSqlReject::ProtectedTable(_))
                ),
                "query-raw must refuse: {refused}"
            );
        }
        assert!(matches!(
            sql_guard::check_execute_raw("UPDATE users SET name = 'x'", &item_policy()),
            Err(sql_guard::RawSqlReject::ProtectedTable(_))
        ));
    }

    /// Every raw statement a shipped plugin or test fixture sends, copied
    /// verbatim, accepted by the function that sends it.
    ///
    /// This is the test that says the guard did not break the site. The
    /// statements were collected by grepping `plugins/` for `query_raw` and
    /// `execute_raw`; a plugin that grows a new one and is not added here is a
    /// plugin whose SQL nobody checked.
    #[test]
    fn every_shipped_plugin_statement_is_still_accepted() {
        // The statement as a site's own host sends it, when that is another.
        let on_a_site_host = |sql: &str| match sql_scope::scope(sql, Uuid::from_u128(1)) {
            Ok(sql_scope::Scoped::Rewritten { sql, .. }) => Some(sql),
            Ok(_) => None,
            Err(refusal) => panic!("a site's host refuses {sql}: {refusal}"),
        };
        // query-raw
        for (plugin, sql) in [
            (
                "trovato_search",
                "SELECT count(*) AS queued FROM search_index_queue",
            ),
            (
                "trovato_scheduled_publishing",
                "SELECT id::text AS id FROM item \
                 WHERE status = 0 \
                 AND fields->>'field_publish_on' IS NOT NULL \
                 AND (fields->>'field_publish_on') ~ '^[0-9]+$' \
                 AND (fields->>'field_publish_on')::bigint <= $1 \
                 ORDER BY id LIMIT $2",
            ),
            (
                "trovato_scheduled_publishing",
                "SELECT id::text AS id FROM item \
                 WHERE status = 1 \
                 AND fields->>'field_unpublish_on' IS NOT NULL \
                 AND (fields->>'field_unpublish_on') ~ '^[0-9]+$' \
                 AND (fields->>'field_unpublish_on')::bigint <= $1 \
                 ORDER BY id LIMIT $2",
            ),
            (
                "trovato_series",
                "SELECT id::text, title FROM item \
                 WHERE type = 'blog' \
                 AND status = 1 \
                 AND fields->>'field_series_title' = $1 \
                 ORDER BY created ASC",
            ),
            (
                "trovato_book",
                "SELECT bp.item_id, bp.book_id, bp.parent_item_id, bp.weight, i.title \
                 FROM book_page bp JOIN item i ON i.id = bp.item_id \
                 WHERE bp.item_id = $1::uuid",
            ),
            (
                "trovato_book",
                "SELECT bp.item_id, bp.book_id, bp.parent_item_id, bp.weight, i.title \
                 FROM book_page bp JOIN item i ON i.id = bp.item_id \
                 WHERE bp.book_id = $1::uuid ORDER BY bp.weight, i.title",
            ),
            (
                "trovato_book",
                "SELECT bp.book_id, i.title, COUNT(*) AS pages \
                 FROM book_page bp JOIN item i ON i.id = bp.book_id \
                 GROUP BY bp.book_id, i.title ORDER BY i.title",
            ),
            ("trovato_book", "SELECT id FROM item WHERE id = $1::uuid"),
            (
                "test_plugin_api",
                "SELECT slug, text, method FROM tpa_notes WHERE user_id = $1::uuid ORDER BY slug",
            ),
            (
                "test_queue_worker",
                "SELECT 1 AS n FROM (SELECT generate_series(1, 1000000000000)) s \
                 WHERE clock_timestamp() >= statement_timestamp() + \
                 make_interval(secs => $1::float8) LIMIT 1",
            ),
            (
                "trovato_scheduled_publishing",
                "SELECT now() AT TIME ZONE $1",
            ),
            (
                "trovato_scheduled_publishing",
                "SELECT to_char(t, 'YYYY-MM-DD\"T\"HH24:MI' || CASE WHEN date_part('second', t) = 0 \
                 THEN '' ELSE ':SS' END) AS local \
                 FROM (SELECT to_timestamp($1) AT TIME ZONE $2 AS t) AS x",
            ),
            (
                "trovato_scheduled_publishing",
                "WITH probe AS (SELECT $1::timestamp AS wall, $2::text AS zone), \
                 cand AS ( \
                   SELECT wall, zone, \
                     ((wall - interval '2 hours') AT TIME ZONE zone) + interval '2 hours' AS before_cand, \
                     ((wall + interval '2 hours') AT TIME ZONE zone) - interval '2 hours' AS after_cand \
                   FROM probe \
                 ) \
                 SELECT EXTRACT(EPOCH FROM before_cand)::bigint AS before_epoch, \
                        EXTRACT(EPOCH FROM after_cand)::bigint AS after_epoch, \
                        (before_cand AT TIME ZONE zone) = wall AS before_rt, \
                        (after_cand AT TIME ZONE zone) = wall AS after_rt \
                 FROM cand",
            ),
            (
                "trovato_groups",
                "SELECT COUNT(*) AS n FROM group_relationship \
                 WHERE group_id = $1::uuid AND kind = 'content'",
            ),
            (
                "trovato_doc_ingest",
                "SELECT type, label, settings -> 'fields' AS fields FROM item_type ORDER BY label",
            ),
            (
                "trovato_doc_ingest",
                "SELECT held.id FROM (SELECT i.id FROM item i WHERE i.type = $1) held \
                 LEFT JOIN doc_ingest_status s ON s.item_id = held.id AND s.source_field = $2",
            ),
            ("test_e2e_callee", "SELECT 1 FROM undeclared_table"),
            (
                "test_lifecycle_taps",
                "SELECT count(*) AS n FROM tlt_marker",
            ),
        ] {
            assert!(
                sql_guard::check_query_raw(sql, &raw_policy(plugin)).is_ok(),
                "{plugin} sends this through query-raw and it must still run: {sql}"
            );
            if let Some(written) = on_a_site_host(sql) {
                assert!(
                    sql_guard::check_query_raw(&written, &raw_policy(plugin)).is_ok(),
                    "{plugin} on a site's host: {written}"
                );
            }
        }

        // execute-raw
        for (plugin, sql) in [
            (
                "trovato_scheduled_publishing",
                "UPDATE item SET fields = fields - 'field_publish_on' WHERE id = $1::uuid",
            ),
            (
                "trovato_scheduled_publishing",
                "UPDATE item SET fields = fields || jsonb_build_object('field_publish_on', $2::bigint) \
                 WHERE id = $1::uuid AND NOT (fields ? 'field_publish_on')",
            ),
            (
                "trovato_doc_ingest",
                "UPDATE doc_ingest_status SET status = 'failed', reason = $4, words = NULL, \
                 changed = EXTRACT(EPOCH FROM NOW())::bigint \
                 WHERE item_id = $1::uuid AND source_field = $2 AND file_id = $3::uuid",
            ),
            (
                "trovato_book",
                "INSERT INTO book_page (item_id, book_id, parent_item_id, weight) \
                 VALUES ($1::uuid, $1::uuid, NULL, 0)",
            ),
            (
                "trovato_book",
                "INSERT INTO book_page (item_id, book_id, parent_item_id, weight) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, $4) \
                 ON CONFLICT (item_id) DO UPDATE SET \
                 book_id = EXCLUDED.book_id, parent_item_id = EXCLUDED.parent_item_id, \
                 weight = EXCLUDED.weight",
            ),
            (
                "trovato_book",
                "DELETE FROM book_page WHERE book_id = $1::uuid",
            ),
            (
                "trovato_book",
                "UPDATE book_page SET parent_item_id = $1::uuid WHERE parent_item_id = $2::uuid",
            ),
            (
                "trovato_book",
                "DELETE FROM book_page WHERE item_id = $1::uuid",
            ),
            (
                "test_plugin_api",
                "INSERT INTO tpa_notes (user_id, slug, text, method) VALUES ($1::uuid, $2, $3, $4) \
                 ON CONFLICT (user_id, slug) DO UPDATE SET text = EXCLUDED.text",
            ),
        ] {
            assert!(
                sql_guard::check_execute_raw(sql, &raw_policy(plugin)).is_ok(),
                "{plugin} sends this through execute-raw and it must still run: {sql}"
            );
            if let Some(written) = on_a_site_host(sql) {
                assert!(
                    sql_guard::check_execute_raw(&written, &raw_policy(plugin)).is_ok(),
                    "{plugin} on a site's host: {written}"
                );
            }
        }
    }

    /// A raw read of `site_config` stays refused. The table holds the SMTP
    /// password and other secrets, so it is on the protected floor. This was
    /// once the statement `trovato_ai` sent for its field rules (B374 moved
    /// that read to the `variables` host interface, which is the supported way
    /// for a plugin to read its own configuration); no shipped plugin sends it
    /// now, and none may.
    #[test]
    fn a_raw_read_of_site_config_is_refused() {
        assert!(matches!(
            sql_guard::check_query_raw(
                "SELECT value FROM site_config WHERE name = $1",
                &item_policy()
            ),
            Err(sql_guard::RawSqlReject::ProtectedTable(_))
        ));
    }

    /// A statement the guard cannot parse is refused rather than passed to the
    /// server to interpret: if this kernel cannot say what a statement does,
    /// it is not in a position to allow it.
    #[test]
    fn unparseable_and_multiple_statements_are_refused() {
        assert!(matches!(
            sql_guard::check_query_raw("SELEKT 1", &item_policy()),
            Err(sql_guard::RawSqlReject::Unparseable(_))
        ));
        // The semicolon check in `do_query_raw` catches this first in
        // production; the guard refuses it on its own too.
        assert!(sql_guard::check_query_raw("SELECT 1; SELECT 2", &item_policy()).is_err());
    }

    /// A lazy, never-connected pool: the WASM-2 table gate rejects before any
    /// query, so these tests need no live Postgres.
    fn lazy_pool() -> Db {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/trovato").expect("lazy pool");
        Db::new(
            pool,
            "probe",
            crate::plugin::limits::ResourceLimits::default(),
        )
    }

    /// A policy allowing exactly `owned` (a migration-owned table) with raw SQL
    /// disabled — the shape a `db`-declaring, non-raw plugin gets.
    fn policy_allowing(table: &str) -> DbPolicy {
        DbPolicy::from_parts("probe", [table.to_string()], false)
    }

    /// The semantic provider's policy over its embedding table.
    fn semantic_policy() -> DbPolicy {
        DbPolicy::from_parts(
            crate::gather::ranked::SEMANTIC_PROVIDER,
            ["item_embeddings".to_string()],
            false,
        )
    }

    /// A site host's scope (hosted tenancy, `host` mode).
    fn on_site() -> crate::tenant_scope::Scope {
        crate::tenant_scope::Scope {
            tenant: uuid::Uuid::now_v7(),
            network_host: false,
        }
    }

    /// The query a series plugin runs for an item's siblings: it names no
    /// tenant, so on a site host it is scoped to the site before it reaches
    /// the pool.
    const SIBLINGS: &str = "SELECT i.id, i.title FROM item i \
                            JOIN series_entry s ON s.item_id = i.id WHERE s.series = $1";

    #[tokio::test]
    async fn raw_sql_over_a_per_site_table_is_scoped_on_a_site_host() {
        let site = on_site();
        let (read, write) = crate::tenant_scope::scope(site, async {
            (
                scope_raw(SIBLINGS).map(|s| s.sql.into_owned()),
                scope_raw("UPDATE comment SET status = 0").map(|s| s.sql.into_owned()),
            )
        })
        .await;
        let tenant = format!("'{}'::UUID", site.tenant);
        assert_eq!(
            read.expect("scoped"),
            format!(
                "SELECT i.id, i.title FROM item i JOIN series_entry s ON s.item_id = i.id \
                 WHERE i.tenant_id = {tenant} AND (s.series = $1)"
            )
        );
        assert_eq!(
            write.expect("scoped"),
            format!("UPDATE comment SET status = 0 WHERE comment.tenant_id = {tenant}")
        );
        // A shape that cannot be scoped is refused with the old code.
        let refused = crate::tenant_scope::scope(site, async {
            do_query_raw(&item_policy(), &lazy_pool(), "TABLE item", &[])
                .await
                .unwrap_err()
        })
        .await;
        assert_eq!(
            refused,
            host_errors::ERR_DDL_REJECTED,
            "the guard refuses it first"
        );
        let refused = crate::tenant_scope::scope(site, async {
            do_query_raw(
                &item_policy(),
                &lazy_pool(),
                "SELECT * FROM ts_stat('SELECT 1 FROM item')",
                &[],
            )
            .await
            .unwrap_err()
        })
        .await;
        assert_eq!(
            refused,
            host_errors::ERR_DDL_REJECTED,
            "the guard refuses this one first too"
        );
        // One that only the scoping refuses.
        let refused = crate::tenant_scope::scope(site, async {
            do_query_raw(
                &item_policy(),
                &lazy_pool(),
                "SELECT 1 FROM item a FULL JOIN other o ON o.item_id = a.id",
                &[],
            )
            .await
            .unwrap_err()
        })
        .await;
        assert_eq!(refused, host_errors::ERR_TABLE_NOT_DECLARED);
    }

    /// A batch op naming a per site table in any case is scoped to the site
    /// on a site host (BG54a; refused before): PostgreSQL folds `Item` to
    /// `item`, and so does the scoping.
    #[tokio::test]
    async fn a_batch_op_names_a_per_site_table_in_any_case_on_a_site_host() {
        let policy = DbPolicy::from_parts("probe", ["Item".to_string()], false)
            .opening("item", TableAccess::Write);
        let shape = Arc::new(TableShape::new(
            [
                ("title", "text", true, false),
                ("tenant_id", "uuid", false, false),
            ],
            [],
        ));
        let site = on_site();
        let scoping = crate::tenant_scope::scope(site, async {
            scoping_for(&policy, "Item", TableAccess::Write, Some(&shape))
        })
        .await;
        assert_eq!(
            scoping,
            Ok(Scoping::Site {
                site: site.tenant,
                shared: false
            })
        );
        // The statement a batch op over `Item` runs stores the site, as one
        // over `item` does.
        let ctx = Ctx {
            scoping: scoping.unwrap(),
            shape: Some(shape),
        };
        let stmt = insert_stmt(&policy, "Item", r#"{"title":"x"}"#, &ctx).unwrap();
        assert_eq!(
            stmt.sql,
            format!(
                "INSERT INTO Item (title, tenant_id) VALUES ($1, '{}'::uuid) RETURNING *",
                site.tenant
            )
        );
    }

    /// A structured call on a per site table is no longer refused on a site
    /// host (BG54a): it is scoped, which needs the table's shape, so with no
    /// database it gets as far as the database.
    #[tokio::test]
    async fn a_structured_call_on_a_per_site_table_is_scoped_on_a_site_host() {
        let policy = DbPolicy::from_parts("probe", ["item".to_string()], false)
            .opening("item", TableAccess::Write);
        let q = r#"{"table":"item","columns":["id"]}"#;
        let failed = crate::tenant_scope::scope(on_site(), async {
            do_select(&policy, &lazy_pool(), q).await.unwrap_err()
        })
        .await;
        assert_eq!(failed, host_errors::ERR_SQL_FAILED);
    }

    /// A plugin that merely declares `item_embeddings` gets no similarity search
    /// of it, on a single site or on a site host; the semantic provider is the
    /// one that does, so it gets as far as the database.
    #[tokio::test]
    async fn only_the_semantic_provider_searches_embeddings() {
        let request = r#"{"table":"item_embeddings","vector":[0.1],"model":"m","limit":5}"#;
        let other = DbPolicy::from_parts("probe", ["item_embeddings".to_string()], false)
            .opening("item_embeddings", TableAccess::Write);
        let single_site = do_similarity_search(&other, &lazy_pool(), request)
            .await
            .unwrap_err();
        assert_eq!(single_site, host_errors::ERR_TABLE_NOT_DECLARED);
        let refused = crate::tenant_scope::scope(on_site(), async {
            do_similarity_search(&other, &lazy_pool(), request)
                .await
                .unwrap_err()
        })
        .await;
        assert_eq!(refused, host_errors::ERR_TABLE_NOT_DECLARED);

        let provider = DbPolicy::from_parts(
            crate::gather::ranked::SEMANTIC_PROVIDER,
            ["item_embeddings".to_string()],
            false,
        );
        let reached_the_database = crate::tenant_scope::scope(on_site(), async {
            do_similarity_search(&provider, &lazy_pool(), request)
                .await
                .unwrap_err()
        })
        .await;
        assert_eq!(reached_the_database, host_errors::ERR_SQL_FAILED);
    }
    /// A plugin's raw SQL over a site tagged kernel table is scoped on a
    /// site host: read as the site's rows and the network's, written as the
    /// site's only. Its structured select is scoped too (BG54a), which needs
    /// the table's shape, so with no database it gets as far as the database.
    #[tokio::test]
    async fn a_plugins_raw_sql_over_a_site_tagged_kernel_table_is_scoped_on_a_site_host() {
        for table in ["plugin_queue", "config_revision"] {
            let policy = DbPolicy::from_parts("probe", [table.to_string()], false)
                .opening(table, TableAccess::Read);
            let q = format!(r#"{{"table":"{table}","columns":["id"]}}"#);
            let site = on_site();
            let (structured, raw) = crate::tenant_scope::scope(site, async {
                (
                    do_select(&policy, &lazy_pool(), &q).await.unwrap_err(),
                    scope_raw(&format!("SELECT * FROM {table}")).map(|s| s.sql.into_owned()),
                )
            })
            .await;
            assert_eq!(structured, host_errors::ERR_SQL_FAILED, "{table}");
            let raw = raw.expect("scoped, not refused");
            assert!(
                raw.contains(&format!(
                    "({table}.tenant_id = '{}'::UUID OR {table}.tenant_id IS NULL)",
                    site.tenant
                )),
                "{raw}"
            );
            // Off a site host, as before.
            let plain = format!("SELECT * FROM {table}");
            let off = scope_raw(&plain).expect("not refused");
            assert_eq!(off.sql, plain);
        }
    }

    /// A plugin's site content table (hosted tenancy part 10) stays open to
    /// its plugin on a site host, read and written by item id: a book's
    /// outline and a document's status save there. Its statements are scoped
    /// to the site like any other, and a write is reported so the host checks
    /// that its row landed on the site.
    #[tokio::test]
    async fn a_plugin_site_content_table_is_scoped_on_a_site_host() {
        for table in crate::tenant_scope::PLUGIN_SITE_TABLES {
            let write = format!("INSERT INTO {table} (item_id) VALUES ($1::uuid)");
            let read = format!("SELECT * FROM {table} WHERE item_id = $1::uuid");
            let joined = format!("SELECT t.* FROM {table} t JOIN item i ON i.id = t.item_id");
            let site = on_site();
            let (write, read, joined) = crate::tenant_scope::scope(site, async {
                (
                    scope_raw(&write).map(|s| (s.sql.into_owned(), s.stamped)),
                    scope_raw(&read).map(|s| (s.sql.into_owned(), s.stamped)),
                    scope_raw(&joined).map(|s| (s.sql.into_owned(), s.stamped)),
                )
            })
            .await;
            let tenant = format!("'{}'::UUID", site.tenant);
            let (write_sql, stamped) = write.expect("a write is scoped");
            assert_eq!(stamped, vec![*table], "{table}");
            assert!(write_sql.contains(&tenant), "{write_sql}");
            let (read_sql, stamped) = read.expect("a read is scoped");
            assert!(stamped.is_empty(), "{table}");
            assert!(
                read_sql.contains(&format!("{table}.tenant_id = {tenant}")),
                "{read_sql}"
            );
            let (joined_sql, _) = joined.expect("a join with a per site table is scoped");
            assert!(
                joined_sql.contains(&format!("i.tenant_id = {tenant}")),
                "{joined_sql}"
            );
            assert!(
                joined_sql.contains(&format!("t.tenant_id = {tenant}")),
                "{joined_sql}"
            );
        }
    }

    #[tokio::test]
    async fn plugin_sql_is_unchanged_off_a_site_host() {
        // No scope (default mode, cron, CLI) and the network host pass, byte
        // for byte.
        let off = scope_raw(SIBLINGS).expect("not refused");
        assert!(matches!(off.sql, std::borrow::Cow::Borrowed(SIBLINGS)));
        assert_eq!(off.site, None);
        let network = crate::tenant_scope::Scope {
            tenant: uuid::Uuid::now_v7(),
            network_host: true,
        };
        let outcome = crate::tenant_scope::scope(network, async {
            scope_raw(SIBLINGS).map(|s| (s.sql.into_owned(), s.site))
        })
        .await;
        assert_eq!(outcome, Ok((SIBLINGS.to_string(), None)));
        // A category's machine name is the main site's there.
        let topics = "SELECT c.label FROM category AS c WHERE c.id = 'topics'";
        let main = scope_raw(topics).expect("not refused");
        assert_eq!(main.site, None);
        assert_eq!(
            main.sql,
            format!(
                "SELECT c.label FROM category AS c WHERE c.tenant_id = '{}'::UUID AND (c.id = 'topics')",
                crate::models::tenant::DEFAULT_TENANT_ID
            )
        );
        // A plugin's own table passes on a site host too, as written.
        let own = crate::tenant_scope::scope(on_site(), async {
            scope_raw("SELECT * FROM series_entry").map(|s| s.sql.into_owned())
        })
        .await;
        assert_eq!(own, Ok("SELECT * FROM series_entry".to_string()));
    }

    #[tokio::test]
    async fn similarity_search_rejects_a_table_the_plugin_does_not_own() {
        let policy = semantic_policy();
        let request = |table: &str| {
            format!(r#"{{"table":"{table}","vector":[0.1,0.2],"model":"m","limit":5}}"#)
        };
        for table in ["item", "users", "other_plugin_table"] {
            assert_eq!(
                do_similarity_search(&policy, &lazy_pool(), &request(table))
                    .await
                    .unwrap_err(),
                host_errors::ERR_TABLE_NOT_DECLARED,
                "{table}"
            );
        }
        assert_eq!(
            do_similarity_search(&policy, &lazy_pool(), &request("item; DROP"))
                .await
                .unwrap_err(),
            host_errors::ERR_INVALID_IDENTIFIER
        );
    }

    #[tokio::test]
    async fn similarity_search_refuses_a_malformed_request() {
        let policy = semantic_policy();
        for body in [
            r#"{"table":"item_embeddings","vector":[],"model":"m","limit":5}"#,
            r#"{"table":"item_embeddings","vector":[1.0],"model":"m","limit":0}"#,
            r#"{"table":"item_embeddings","vector":[1.0],"model":"m","limit":99999999}"#,
            r#"{"table":"item_embeddings","vector":[1.0],"model":"m","limit":1,"order":"x"}"#,
            "not json",
        ] {
            assert_eq!(
                do_similarity_search(&policy, &lazy_pool(), body)
                    .await
                    .unwrap_err(),
                host_errors::ERR_PARAM_DESERIALIZE,
                "{body}"
            );
        }
    }

    #[tokio::test]
    async fn do_select_rejects_undeclared_table() {
        let policy = policy_allowing("owned_items");
        let q = r#"{"table":"users","columns":["id"]}"#;
        assert_eq!(
            do_select(&policy, &lazy_pool(), q).await.unwrap_err(),
            host_errors::ERR_TABLE_NOT_DECLARED
        );
    }

    #[tokio::test]
    async fn do_insert_rejects_undeclared_table() {
        let policy = policy_allowing("owned_items");
        assert_eq!(
            do_insert(&policy, &lazy_pool(), "users", r#"{"name":"x"}"#)
                .await
                .unwrap_err(),
            host_errors::ERR_TABLE_NOT_DECLARED
        );
    }

    #[tokio::test]
    async fn do_update_rejects_undeclared_table() {
        let policy = policy_allowing("owned_items");
        assert_eq!(
            do_update(
                &policy,
                &lazy_pool(),
                "users",
                r#"{"name":"x"}"#,
                r#"{"id":1}"#
            )
            .await
            .unwrap_err(),
            host_errors::ERR_TABLE_NOT_DECLARED
        );
    }

    #[tokio::test]
    async fn do_delete_rejects_undeclared_table() {
        let policy = policy_allowing("owned_items");
        assert_eq!(
            do_delete(&policy, &lazy_pool(), "users", r#"{"id":1}"#)
                .await
                .unwrap_err(),
            host_errors::ERR_TABLE_NOT_DECLARED
        );
    }

    #[test]
    fn enforce_table_maps_allow_and_deny_to_codes() {
        let policy = policy_allowing("owned_items");
        // Migration-owned/declared table passes the gate.
        assert!(enforce_table(&policy, "owned_items", TableAccess::Read).is_ok());
        // Anything else maps to the ABI code.
        assert_eq!(
            enforce_table(&policy, "secrets", TableAccess::Read).unwrap_err(),
            host_errors::ERR_TABLE_NOT_DECLARED
        );
    }

    #[test]
    fn a_statement_is_sent_as_a_text_of_its_parameters_types() {
        let sql = "SELECT $1 -- why";
        // All text, or none: the bare text.
        assert_eq!(typed_text(sql, &["text", "text"]), sql);
        assert_eq!(typed_text(sql, &[]), sql);
        // Any other type names them all.
        assert_eq!(typed_text(sql, &["int8"]), "SELECT $1 -- why\n/* int8 */");
        assert_eq!(
            typed_text(sql, &["text", "null"]),
            "SELECT $1 -- why\n/* text null */"
        );
        assert_ne!(typed_text(sql, &["int8"]), typed_text(sql, &["float8"]));
        // A plugin's text ending in a comment is named even when all text, so
        // it is never a text made for another type.
        let forged = "SELECT $1 -- why\n/* int8 */";
        assert_ne!(typed_text(forged, &["text"]), typed_text(sql, &["int8"]));
        assert_eq!(
            typed_text(forged, &["text"]),
            format!("{forged}\n/* text */")
        );
    }

    #[test]
    fn valid_identifier_regex() {
        assert!(VALID_IDENTIFIER.is_match("item"));
        assert!(VALID_IDENTIFIER.is_match("_private"));
        assert!(VALID_IDENTIFIER.is_match("Content_Type_2"));
        assert!(!VALID_IDENTIFIER.is_match("1bad"));
        assert!(!VALID_IDENTIFIER.is_match("no spaces"));
        assert!(!VALID_IDENTIFIER.is_match("no-dashes"));
        assert!(!VALID_IDENTIFIER.is_match("no.dots"));
        assert!(!VALID_IDENTIFIER.is_match(""));
        assert!(!VALID_IDENTIFIER.is_match("Robert'; DROP TABLE students;--"));
    }

    // ── BG54a: plugin storage per site, in the statement builders ──────

    const SITE: uuid::Uuid = uuid::Uuid::from_u128(0x0193_a5a0_0002_7000_8000_0000_0000_00a1);

    fn notes_shape() -> Arc<TableShape> {
        Arc::new(TableShape::new(
            [
                ("id", "uuid", false, false),
                ("slug", "text", true, false),
                ("title", "text", true, false),
                ("hits", "bigint", false, false),
                ("tenant_id", "uuid", false, false),
            ],
            [vec!["id"], vec!["tenant_id", "slug"]],
        ))
    }

    fn on_site_ctx(shared: bool) -> Ctx {
        Ctx {
            scoping: Scoping::Site { site: SITE, shared },
            shape: Some(notes_shape()),
        }
    }

    fn notes_policy() -> DbPolicy {
        DbPolicy::from_parts(
            "notes",
            ["bg54_note", "group_type", "comment"].map(String::from),
            false,
        )
        .opening("group_type", TableAccess::Write)
        .opening("comment", TableAccess::Write)
    }

    #[test]
    fn a_select_on_a_site_host_is_filtered_to_the_site() {
        let stmt = select_stmt(
            &notes_policy(),
            r#"{"table":"bg54_note","where":{"run":"r"},"order":[{"column":"slug"}],"limit":5}"#,
            &on_site_ctx(false),
        )
        .unwrap();
        assert_eq!(
            stmt.sql,
            format!(
                "SELECT * FROM bg54_note WHERE run = $1 AND tenant_id = '{SITE}'::uuid \
                 ORDER BY slug ASC LIMIT $2"
            )
        );
        let bare = select_stmt(
            &notes_policy(),
            r#"{"table":"bg54_note"}"#,
            &on_site_ctx(false),
        )
        .unwrap();
        assert_eq!(
            bare.sql,
            format!("SELECT * FROM bg54_note WHERE tenant_id = '{SITE}'::uuid")
        );
    }

    #[test]
    fn a_select_of_a_shared_table_also_reads_the_networks_rows() {
        let stmt = select_stmt(
            &notes_policy(),
            r#"{"table":"group_type","columns":["machine_name"]}"#,
            &on_site_ctx(true),
        )
        .unwrap();
        assert_eq!(
            stmt.sql,
            format!(
                "SELECT machine_name FROM group_type \
                 WHERE (tenant_id = '{SITE}'::uuid OR tenant_id IS NULL)"
            )
        );
    }

    #[test]
    fn an_insert_on_a_site_host_stores_the_site_whatever_it_says() {
        let other = uuid::Uuid::now_v7();
        let stmt = insert_stmt(
            &notes_policy(),
            "bg54_note",
            &format!(r#"{{"slug":"a","tenant_id":"{other}"}}"#),
            &on_site_ctx(false),
        )
        .unwrap();
        assert_eq!(
            stmt.sql,
            format!(
                "INSERT INTO bg54_note (slug, tenant_id) VALUES ($1, '{SITE}'::uuid) RETURNING *"
            )
        );
        assert_eq!(stmt.params, vec![serde_json::json!("a")]);
        // Even a shared table's insert is the site's, never the network's.
        let shared = insert_stmt(
            &notes_policy(),
            "group_type",
            r#"{"slug":"b","tenant_id":null}"#,
            &on_site_ctx(true),
        )
        .unwrap();
        assert!(
            shared
                .sql
                .ends_with(&format!("VALUES ($1, '{SITE}'::uuid) RETURNING *"))
        );
    }

    #[test]
    fn insert_many_on_a_site_host_stamps_every_row() {
        let stmt = insert_many_stmt(
            &notes_policy(),
            "bg54_note",
            r#"[{"slug":"a"},{"slug":"b"}]"#,
            &on_site_ctx(false),
        )
        .unwrap();
        assert_eq!(
            stmt.sql,
            format!(
                "INSERT INTO bg54_note (slug, tenant_id) VALUES ($1, '{SITE}'::uuid), \
                 ($2, '{SITE}'::uuid)"
            )
        );
    }

    #[test]
    fn an_update_on_a_site_host_reaches_the_sites_rows_and_never_sets_the_site() {
        let stmt = update_stmt(
            &notes_policy(),
            "bg54_note",
            r#"{"title":"t"}"#,
            r#"{"hits":1}"#,
            r#"{"slug":"a"}"#,
            &on_site_ctx(false),
        )
        .unwrap();
        assert_eq!(
            stmt.sql,
            format!(
                "UPDATE bg54_note SET title = $1, hits = hits + $2 \
                 WHERE slug = $3 AND tenant_id = '{SITE}'::uuid"
            )
        );
        // A shared table's network rows are never written: the same
        // predicate, with no `OR tenant_id IS NULL`.
        let shared = update_stmt(
            &notes_policy(),
            "group_type",
            r#"{"label":"x"}"#,
            "{}",
            r#"{"machine_name":"m"}"#,
            &on_site_ctx(true),
        )
        .unwrap();
        assert!(
            shared
                .sql
                .ends_with(&format!("AND tenant_id = '{SITE}'::uuid"))
        );
        for (set, add) in [(r#"{"tenant_id":"x"}"#, "{}"), ("{}", r#"{"tenant_id":1}"#)] {
            assert_eq!(
                update_stmt(
                    &notes_policy(),
                    "bg54_note",
                    set,
                    add,
                    r#"{"slug":"a"}"#,
                    &on_site_ctx(false)
                )
                .err(),
                Some(host_errors::ERR_PARAM_DESERIALIZE),
                "{set} {add}"
            );
        }
    }

    #[test]
    fn a_delete_on_a_site_host_reaches_the_sites_rows_only() {
        let stmt = delete_stmt(
            &notes_policy(),
            "bg54_note",
            r#"[{"field":"slug","op":"in","value":["a","b"]}]"#,
            &on_site_ctx(false),
        )
        .unwrap();
        assert_eq!(
            stmt.sql,
            format!("DELETE FROM bg54_note WHERE slug IN ($1, $2) AND tenant_id = '{SITE}'::uuid")
        );
    }

    #[test]
    fn an_upsert_on_a_site_host_conflicts_on_the_sites_key_and_updates_its_rows_only() {
        let stmt = upsert_stmt(
            &notes_policy(),
            "bg54_note",
            r#"{"slug":"a","title":"t"}"#,
            r#"{"target":["slug"]}"#,
            &on_site_ctx(false),
        )
        .unwrap();
        assert_eq!(
            stmt.sql,
            format!(
                "INSERT INTO bg54_note (slug, title, tenant_id) VALUES ($1, $2, '{SITE}'::uuid) \
                 ON CONFLICT (tenant_id, slug) DO UPDATE SET title = EXCLUDED.title \
                 WHERE bg54_note.tenant_id = '{SITE}'::uuid RETURNING *"
            )
        );
        assert_eq!(
            upsert_stmt(
                &notes_policy(),
                "bg54_note",
                r#"{"slug":"a","tenant_id":"x"}"#,
                r#"{"target":["slug"],"update":["tenant_id"]}"#,
                &on_site_ctx(false),
            )
            .err(),
            Some(host_errors::ERR_PARAM_DESERIALIZE),
            "an upsert may not update the site"
        );
    }

    #[test]
    fn off_a_site_host_an_upsert_finds_a_widened_key() {
        let open = Ctx {
            scoping: Scoping::Open,
            shape: Some(notes_shape()),
        };
        let stmt = upsert_stmt(
            &notes_policy(),
            "bg54_note",
            r#"{"slug":"a","title":"t"}"#,
            r#"{"target":["slug"]}"#,
            &open,
        )
        .unwrap();
        assert_eq!(
            stmt.sql,
            "INSERT INTO bg54_note (slug, title) VALUES ($1, $2) \
             ON CONFLICT (tenant_id, slug) DO UPDATE SET title = EXCLUDED.title RETURNING *"
        );
        // A key that is unique as it is stays as it is.
        let by_id = upsert_stmt(
            &notes_policy(),
            "bg54_note",
            r#"{"id":"x","title":"t"}"#,
            r#"{"target":["id"]}"#,
            &open,
        )
        .unwrap();
        assert!(
            by_id.sql.contains("ON CONFLICT (id) DO UPDATE"),
            "{}",
            by_id.sql
        );
    }

    #[test]
    fn off_a_site_host_the_statements_are_as_they_were() {
        let ctx = Ctx::default();
        let p = notes_policy();
        assert_eq!(
            select_stmt(
                &p,
                r#"{"table":"bg54_note","where":{"slug":"a"},"limit":1}"#,
                &ctx
            )
            .unwrap()
            .sql,
            "SELECT * FROM bg54_note WHERE slug = $1 LIMIT $2"
        );
        assert_eq!(
            insert_stmt(&p, "bg54_note", r#"{"slug":"a"}"#, &ctx)
                .unwrap()
                .sql,
            "INSERT INTO bg54_note (slug) VALUES ($1) RETURNING *"
        );
        assert_eq!(
            update_stmt(
                &p,
                "bg54_note",
                r#"{"title":"t"}"#,
                "{}",
                r#"{"slug":"a"}"#,
                &ctx
            )
            .unwrap()
            .sql,
            "UPDATE bg54_note SET title = $1 WHERE slug = $2"
        );
        assert_eq!(
            delete_stmt(&p, "bg54_note", r#"{"slug":"a"}"#, &ctx)
                .unwrap()
                .sql,
            "DELETE FROM bg54_note WHERE slug = $1"
        );
        assert_eq!(
            upsert_stmt(
                &p,
                "bg54_note",
                r#"{"slug":"a","title":"t"}"#,
                r#"{"target":["slug"]}"#,
                &ctx
            )
            .unwrap()
            .sql,
            "INSERT INTO bg54_note (slug, title) VALUES ($1, $2) \
             ON CONFLICT (slug) DO UPDATE SET title = EXCLUDED.title RETURNING *"
        );
        assert_eq!(
            insert_many_stmt(&p, "bg54_note", r#"[{"slug":"a"}]"#, &ctx)
                .unwrap()
                .sql,
            "INSERT INTO bg54_note (slug) VALUES ($1)"
        );
    }

    #[test]
    fn a_text_value_for_a_column_that_is_not_text_is_cast_to_its_type() {
        let ctx = Ctx {
            scoping: Scoping::Open,
            shape: Some(notes_shape()),
        };
        let p = notes_policy();
        assert_eq!(
            update_stmt(
                &p,
                "bg54_note",
                r#"{"hits":2,"title":"t"}"#,
                "{}",
                r#"{"id":"x"}"#,
                &ctx
            )
            .unwrap()
            .sql,
            "UPDATE bg54_note SET hits = $1, title = $2 WHERE id = $3::uuid"
        );
        assert_eq!(
            insert_stmt(&p, "bg54_note", r#"{"id":"x","slug":"a"}"#, &ctx)
                .unwrap()
                .sql,
            "INSERT INTO bg54_note (id, slug) VALUES ($1::uuid, $2) RETURNING *"
        );
        assert_eq!(
            select_stmt(&p, r#"{"table":"bg54_note","where":{"id":"x"}}"#, &ctx)
                .unwrap()
                .sql,
            "SELECT * FROM bg54_note WHERE id = $1::uuid"
        );
    }

    #[tokio::test]
    async fn the_scoping_of_a_table_on_a_site_host() {
        let notes = notes_shape();
        let shared = Arc::new(TableShape::new(
            [
                ("machine_name", "character varying(64)", true, false),
                ("tenant_id", "uuid", false, true),
            ],
            [vec!["tenant_id", "machine_name"]],
        ));
        let untagged = Arc::new(TableShape::new(
            [("id", "uuid", false, false)],
            [vec!["id"]],
        ));
        let policy = DbPolicy::from_parts(
            "probe",
            [
                "item",
                "group_type",
                "group_membership_role",
                "item_unique",
                "item_aggregate",
                "mine",
            ]
            .map(String::from),
            false,
        )
        .opening("item", TableAccess::Write)
        .opening("group_type", TableAccess::Write)
        .opening("group_membership_role", TableAccess::Write);
        let site = on_site();
        let answers = crate::tenant_scope::scope(site, async {
            (
                scoping_for(&policy, "item", TableAccess::Write, Some(&notes)),
                scoping_for(&policy, "group_type", TableAccess::Write, Some(&shared)),
                scoping_for(
                    &policy,
                    "group_membership_role",
                    TableAccess::Write,
                    Some(&untagged),
                ),
                scoping_for(&policy, "item_unique", TableAccess::Write, Some(&notes)),
                scoping_for(&policy, "mine", TableAccess::Write, Some(&untagged)),
                scoping_for(
                    &policy,
                    "item_aggregate",
                    TableAccess::Write,
                    Some(&untagged),
                ),
            )
        })
        .await;
        assert_eq!(
            answers.0,
            Ok(Scoping::Site {
                site: site.tenant,
                shared: false
            })
        );
        assert_eq!(
            answers.1,
            Ok(Scoping::Site {
                site: site.tenant,
                shared: true
            })
        );
        assert_eq!(
            answers.2,
            Err(host_errors::ERR_TABLE_NOT_DECLARED),
            "a per site table with no tenant_id fails closed"
        );
        assert_eq!(
            answers.3,
            Err(host_errors::ERR_TABLE_NOT_DECLARED),
            "the kernel's own claims stay the kernel's"
        );
        assert_eq!(answers.4, Ok(Scoping::Open), "a plugin's network table");
        assert_eq!(
            answers.5,
            Err(host_errors::ERR_TABLE_NOT_DECLARED),
            "the kernel's counts stay the kernel's"
        );
        // Off a site host nothing is scoped.
        assert_eq!(
            scoping_for(&policy, "item", TableAccess::Write, Some(&notes)),
            Ok(Scoping::Open)
        );
    }

    #[tokio::test]
    async fn a_declared_table_never_shares_its_null_rows_with_a_site() {
        crate::tenant_scope::declare_plugin_site_tables(["bg54_unit_nullable"]);
        let nullable = Arc::new(TableShape::new(
            [
                ("slug", "text", true, false),
                ("tenant_id", "uuid", false, true),
            ],
            [vec!["tenant_id", "slug"]],
        ));
        let policy = DbPolicy::from_parts("probe", ["bg54_unit_nullable".to_string()], false);
        let site = on_site();
        let answer = crate::tenant_scope::scope(site, async {
            scoping_for(
                &policy,
                "bg54_unit_nullable",
                TableAccess::Write,
                Some(&nullable),
            )
        })
        .await;
        assert_eq!(
            answer,
            Ok(Scoping::Site {
                site: site.tenant,
                shared: false
            }),
            "a plugin table's NULL tenant is no site's, not every site's"
        );
    }

    #[test]
    fn only_a_declared_table_without_tenant_id_is_read_from_the_catalog_again() {
        let untagged = TableShape::new([("id", "uuid", false, false)], [vec!["id"]]);
        let tagged = notes_shape();
        assert!(wants_fresh_shape("bg54_unit_note", Some(&untagged)));
        assert!(!wants_fresh_shape("bg54_unit_note", Some(&tagged)));
        assert!(!wants_fresh_shape("bg54_unit_note", None));
        assert!(
            !wants_fresh_shape("group_membership_role", Some(&untagged)),
            "a kernel table gains tenant_id only with a kernel release"
        );
    }

    #[tokio::test]
    async fn raw_sql_over_a_declared_site_table_is_scoped_on_a_site_host() {
        crate::tenant_scope::declare_plugin_site_tables(["bg54_unit_note"]);
        let sql = "SELECT * FROM bg54_unit_note";
        let site = on_site();
        let scoped = crate::tenant_scope::scope(site, async {
            scope_raw(sql).map(|scoped| scoped.sql.into_owned())
        })
        .await
        .expect("a declared table is scoped, not refused");
        assert!(
            scoped.contains(&format!(
                "bg54_unit_note.tenant_id = '{}'::UUID",
                site.tenant
            )),
            "{scoped}"
        );
        let off = scope_raw(sql).expect("off a site host nothing is refused");
        assert_eq!(off.sql, sql);
        assert!(matches!(off.sql, std::borrow::Cow::Borrowed(_)));
    }
}
