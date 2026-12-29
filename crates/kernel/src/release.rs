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
pub fn refusal(
    _version: &str,
    _earlier: &[&str],
    _schema: Option<&str>,
    _servers_stopped: bool,
) -> Option<String> {
    None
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
        let message = refusal("1.0.0", EARLIER, Some("0.8.0"), true).expect("refused");
        assert!(message.contains("0.10.0, 1.0.0"), "{message}");
    }
}
