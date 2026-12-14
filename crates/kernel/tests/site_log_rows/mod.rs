//! Site log rows a test owns, and the view of `/admin/reports/log` that shows
//! only them (B602).
//!
//! `system_log` is one table every target writes: the kernel's own warnings,
//! the AI switch's audit rows, and the rows tests insert. `/admin/reports/log`
//! lists all of it, newest first, a page at a time. A test that reads the
//! unfiltered page reads whatever its neighbours wrote and left: in one CI
//! shard `admin_i18n_test` failed on two AI switch rows another target had
//! left behind, and a test that expects its own row on the first page loses
//! it to any 50 rows written after it.
//!
//! So a test that reads the site log writes its rows through [`own_rows`],
//! which tags every message with the test's marker and registers their
//! removal in the same call, and reads them through [`page_for`], the page
//! filtered to that marker. The marker is the only thing the filter and the
//! cleanup match on, so neither can reach another test's rows.
//!
//! A module of the targets that say `mod site_log_rows;`, not a part of the
//! shared fixture: a change here reruns those targets only.

use sqlx::PgPool;

/// One site log row to write: `message` gets the marker appended.
pub struct Row<'a> {
    /// `error`, `warn` or `info`.
    pub level: &'a str,
    /// The row's type.
    pub log_type: &'a str,
    /// The message, before the marker.
    pub message: &'a str,
    /// The context column, as stored. Any JSON: the kernel's own rows hold
    /// strings, the AI switch's hold booleans and numbers too.
    pub context: serde_json::Value,
}

/// A marker no other test, and no other copy of this test, writes:
/// `prefix` and a fresh UUID, letters and digits only, so it filters and
/// matches as itself.
///
/// # Panics
///
/// When `prefix` holds anything but ASCII letters and digits.
pub fn marker(prefix: &str) -> String {
    assert!(
        !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_alphanumeric()),
        "a site log marker prefix is letters and digits: {prefix:?}"
    );
    format!("{prefix}{}", uuid::Uuid::now_v7().simple())
}

/// Write `rows`, each message ending in ` {marker}`, and register their
/// removal when the running test ends (see `common::defer_cleanup`),
/// whether it passes or fails.
///
/// # Panics
///
/// When `marker` is not one [`marker`] made, or the insert fails.
pub async fn own_rows(db: &PgPool, marker: &str, rows: &[Row<'_>]) {
    assert!(
        marker.len() > 32 && marker.chars().all(|c| c.is_ascii_alphanumeric()),
        "use site_log_rows::marker for a site log marker: {marker:?}"
    );
    // Registered before the insert: a cleanup below a failing statement never runs.
    let pool = db.clone();
    let owned = marker.to_string();
    super::common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM system_log WHERE strpos(message, $1) > 0")
            .bind(owned)
            .execute(&pool)
            .await
            .expect("remove this test's site log rows");
    });
    let now = chrono::Utc::now().timestamp();
    for row in rows {
        sqlx::query(
            "INSERT INTO system_log (created, level, log_type, message, context) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(now)
        .bind(row.level)
        .bind(row.log_type)
        .bind(format!("{} {marker}", row.message))
        .bind(&row.context)
        .execute(db)
        .await
        .expect("write a site log row");
    }
}

/// `/admin/reports/log` filtered to the rows carrying `marker`, with any
/// further `level`, `type` or `sort` parameters in `extra` (`"level=error"`).
pub fn page_for(marker: &str, extra: &str) -> String {
    if extra.is_empty() {
        format!("/admin/reports/log?q={marker}")
    } else {
        format!("/admin/reports/log?q={marker}&{extra}")
    }
}
