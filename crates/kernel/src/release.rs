//! Which release a schema belongs to, and which release may touch it.
//!
//! A migration keeps only the release before it working
//! ([`crate::migration_rule`]), so a schema may move one release at a time
//! while servers run on it. `trovato_release` holds one row per completed
//! migration run, and [`refusal`] decides from the newest row. A row marked as
//! a rollback floor is a security release: a binary older than it does not
//! serve on that schema ([`crate::migrate::Report`]).
//!
//! The version lists are written by `scripts/sync-version.sh`.

use std::cmp::Ordering;

use anyhow::{Context, Result, bail};
use sqlx::{Connection, PgConnection};

use crate::update_status::compare_versions;

/// This binary's release.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Every release before this one, oldest first, from the release tags.
#[rustfmt::skip] // one line, so the script that writes it need not format it
pub const EARLIER_RELEASES: &[&str] = &["0.99.0", "0.100.0", "0.101.0", "0.102.0", "0.103.0", "0.104.0", "0.105.0", "0.106.0", "0.107.0"];

/// The releases up to this one whose `UPGRADING.md` entry says
/// `Rollback floor: yes`, oldest first.
#[rustfmt::skip] // as above
pub const ROLLBACK_FLOORS: &[&str] = &[];

/// The release this one upgrades from with its servers still running.
pub const PREVIOUS_RELEASE: &str = EARLIER_RELEASES[EARLIER_RELEASES.len() - 1];

/// Why release `version`, which follows `earlier`, must not migrate a schema
/// that belongs to release `schema`; `None` when it may.
///
/// No recorded release (a fresh install, or a schema from before releases were
/// recorded) is always accepted.
pub fn refusal(
    version: &str,
    earlier: &[&str],
    schema: Option<&str>,
    servers_stopped: bool,
) -> Option<String> {
    let schema = schema?;
    if schema == version || earlier.last() == Some(&schema) {
        return None;
    }
    match compare_versions(schema, version) {
        None => {
            return Some(format!(
                "the schema belongs to release {schema:?}, which is no release number"
            ));
        }
        Some(Ordering::Greater) => {
            return Some(format!(
                "the schema belongs to release {schema}, newer than this one ({version}): \
                 migrate with {schema} or a later release"
            ));
        }
        Some(_) => {}
    }
    let mut way: Vec<&str> = earlier
        .iter()
        .copied()
        .filter(|release| is_newer(release, schema))
        .collect();
    way.push(version);

    if major(schema) != major(version) {
        // The last release of each major version, and the first of the next.
        let stops: Vec<&str> = (0..way.len())
            .filter(|&i| {
                let before = if i == 0 { schema } else { way[i - 1] };
                let after = way.get(i + 1).copied();
                major(before) != major(way[i])
                    || after.is_none_or(|next| major(next) != major(way[i]))
            })
            .map(|i| way[i])
            .collect();
        return Some(format!(
            "the schema belongs to release {schema}, and a new major version upgrades only \
             from the last release of the one before it, --servers-stopped or not. \
             Stop every server, take a backup, and run each of these releases' own \
             `trovato migrate --servers-stopped`, in order: {}",
            stops.join(", ")
        ));
    }
    if servers_stopped {
        return None;
    }
    let in_order = if way.len() > 1 {
        format!(
            "upgrade through each of these releases in order: {}",
            way.join(", ")
        )
    } else {
        "upgrade through every release between them, in order".to_string()
    };
    Some(format!(
        "the schema belongs to release {schema}, which is not the one before this one \
         ({version}): servers still running it may fail on the new schema.\n\
         Either {in_order}.\n\
         Or stop every server, take a backup, and run `trovato migrate --servers-stopped`."
    ))
}

fn major(version: &str) -> &str {
    version.split('.').next().unwrap_or(version)
}

fn is_newer(release: &str, than: &str) -> bool {
    compare_versions(release, than) == Some(Ordering::Greater)
}

/// Whether a schema of release `schema` has this release's migrations.
pub(crate) fn is_reached(schema: &str) -> bool {
    schema == VERSION || is_newer(schema, VERSION)
}

/// The release the schema belongs to; `None` when none is recorded.
pub async fn of_schema(conn: &mut PgConnection) -> Result<Option<String>> {
    if !crate::migrate::table_exists(conn, "trovato_release").await? {
        return Ok(None);
    }
    sqlx::query_scalar("SELECT version FROM trovato_release ORDER BY id DESC LIMIT 1")
        .fetch_optional(conn)
        .await
        .context("failed to read trovato_release")
}

/// Why this binary must not serve on the schema: a security release newer than
/// it has migrated there. `None` when it may.
pub(crate) async fn below_floor(conn: &mut PgConnection) -> Result<Option<String>> {
    if !crate::migrate::table_exists(conn, "trovato_release").await? {
        return Ok(None);
    }
    let floors: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT version FROM trovato_release WHERE rollback_floor")
            .fetch_all(conn)
            .await
            .context("failed to read trovato_release")?;
    Ok(floors
        .iter()
        .filter(|floor| is_newer(floor, VERSION))
        .max_by(|a, b| compare_versions(a, b).unwrap_or(Ordering::Equal))
        .map(|floor| {
            format!(
                "release {floor} fixed a security hole that this older release ({VERSION}) \
                 would reopen: run {floor} or a later release"
            )
        }))
}

/// Fail when a server or a command must not migrate, as it starts, a schema of
/// release `schema`. A newer release's is accepted: that is a rollback, and
/// nothing is pending.
pub fn check_at_start(schema: Option<&str>) -> Result<()> {
    if schema.is_some_and(|s| is_newer(s, VERSION)) {
        return Ok(());
    }
    check(schema, false)
}

/// Fail when this release must not migrate a schema of release `schema`.
pub(crate) fn check(schema: Option<&str>, servers_stopped: bool) -> Result<()> {
    match refusal(VERSION, EARLIER_RELEASES, schema, servers_stopped) {
        Some(reason) => bail!(reason),
        None => Ok(()),
    }
}

/// Record that every migration of release `version`, whose rollback floors are
/// `floors`, is applied.
///
/// A floor this run skipped over is recorded first: its fix is in this release
/// too, so a rollback to before it reopens the same hole.
pub async fn record(conn: &mut PgConnection, version: &str, floors: &[&str]) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let mut tx = conn.begin().await?;
    for floor in floors.iter().filter(|floor| **floor != version) {
        sqlx::query(
            "INSERT INTO trovato_release (version, applied_at, rollback_floor) \
             SELECT $1, $2, true \
             WHERE NOT EXISTS (SELECT 1 FROM trovato_release WHERE version = $1 AND rollback_floor)",
        )
        .bind(floor)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("failed to record a rollback floor")?;
    }
    sqlx::query(
        "INSERT INTO trovato_release (version, applied_at, rollback_floor) VALUES ($1, $2, $3)",
    )
    .bind(version)
    .bind(now)
    .bind(floors.contains(&version))
    .execute(&mut *tx)
    .await
    .context("failed to record the release")?;
    tx.commit().await?;
    Ok(())
}

/// [`record`] for a server that migrated as it started, unless the schema
/// belongs to this release already or to a newer one.
pub(crate) async fn record_at_start(conn: &mut PgConnection) -> Result<()> {
    match of_schema(conn).await? {
        Some(schema) if is_reached(&schema) => Ok(()),
        _ => record(conn, VERSION, ROLLBACK_FLOORS).await,
    }
}

#[cfg(test)]
mod tests {
    use super::refusal;

    #[test]
    fn a_schema_moves_one_release_at_a_time_while_servers_run() {
        const EARLIER: &[&str] = &["0.8.0", "0.9.0", "0.10.0", "1.0.0", "1.1.0", "1.2.0"];
        const STOPPED: bool = true;
        const RUNNING: bool = false;
        // The release, the schema's release, whether the servers are stopped,
        // and what the refusal says (nothing: it may migrate).
        let cases: &[(&str, Option<&str>, bool, &[&str])] = &[
            ("1.3.0", None, RUNNING, &[]),
            ("1.3.0", Some("1.3.0"), RUNNING, &[]),
            ("1.3.0", Some("1.2.0"), RUNNING, &[]),
            (
                "1.3.0",
                Some("1.0.0"),
                RUNNING,
                &["1.1.0, 1.2.0, 1.3.0", "backup", "migrate --servers-stopped"],
            ),
            ("1.3.0", Some("1.0.0"), STOPPED, &[]),
            // A release the binary does not know cannot be listed around.
            (
                "1.3.0",
                Some("1.2.1"),
                RUNNING,
                &["1.2.1", "1.3.0", "migrate --servers-stopped"],
            ),
            // Across a major version: the last release of each, then the first.
            ("1.3.0", Some("0.8.0"), RUNNING, &["0.10.0, 1.0.0, 1.3.0"]),
            ("1.3.0", Some("0.8.0"), STOPPED, &["0.10.0, 1.0.0, 1.3.0"]),
            ("1.3.0", Some("0.10.0"), STOPPED, &["1.0.0, 1.3.0"]),
            ("1.3.0", Some("1.4.0"), RUNNING, &["1.4.0", "newer"]),
            ("1.3.0", Some("1.4.0"), STOPPED, &["1.4.0", "newer"]),
            ("1.3.0", Some("1.10.0"), STOPPED, &["1.10.0", "newer"]),
            ("1.3.0", Some("unreadable"), STOPPED, &["unreadable"]),
        ];
        for (version, schema, stopped, says) in cases {
            let case = format!("{schema:?} to {version}, stopped: {stopped}");
            match refusal(version, EARLIER, *schema, *stopped) {
                None => assert!(says.is_empty(), "{case}: allowed"),
                Some(message) => {
                    assert!(!says.is_empty(), "{case}: refused: {message}");
                    for part in *says {
                        assert!(message.contains(part), "{case}: {message}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_first_release_of_a_major_takes_only_the_last_one_before_it() {
        const EARLIER: &[&str] = &["0.8.0", "0.9.0", "0.10.0"];
        assert_eq!(refusal("1.0.0", EARLIER, Some("0.10.0"), false), None);
        let message = refusal("1.0.0", EARLIER, Some("0.8.0"), true).unwrap_or_default();
        assert!(message.contains("0.10.0, 1.0.0"), "{message}");
    }
}
