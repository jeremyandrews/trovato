//! The kernel's own tables, in one list.
//!
//! Who may reach a table is decided in several places: the plugin allowlist
//! ([`super::db_policy`]), the raw SQL guard ([`crate::host::sql_guard`]), the
//! tables a manifest may declare ([`super::PluginInfo`]), the tables an
//! uninstall drops ([`super::lifecycle`]) and the tables a gather never reads.
//! All of them ask this module what is the kernel's.
//!
//! The list is derived, never written by hand: [`kernel_tables`] reads the
//! migrations this binary embeds, in the order they run, and follows every
//! table and view they create, rename and drop. `plugin_kernel_tables_test` compares
//! the result with a freshly migrated database, so a migration that makes a
//! table in a way this reading misses fails there, and is then named in
//! `UNREAD`.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

/// Relations the kernel's migrations do not name where [`apply`] can read it:
/// the ledger `sqlx` makes before the first migration runs. A partition or a
/// table made from a name a function builds belongs here too.
const UNREAD: &[&str] = &["_sqlx_migrations"];

/// A name, quoted or not, with an optional schema in front.
const NAME: &str =
    r#"(?:"[^"]+"|[A-Za-z_][A-Za-z0-9_$]*)(?:\s*\.\s*(?:"[^"]+"|[A-Za-z_][A-Za-z0-9_$]*))?"#;

/// `CREATE`, `ALTER ... RENAME TO` and `DROP` of a table or a view.
///
/// # Panics
///
/// Panics if the hard-coded regex literal is invalid (impossible in practice).
#[allow(clippy::expect_used)] // the pattern is a constant
static RELATION_DDL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\b(?:create\s+(?:or\s+replace\s+)?(?P<temp>(?:global\s+|local\s+)?temp(?:orary)?\s+)?(?:(?:unlogged|foreign|recursive|materialized)\s+)*(?:table|view)\s+(?:if\s+not\s+exists\s+)?(?P<made>{NAME})|alter\s+(?:foreign\s+table|table|materialized\s+view|view)\s+(?:if\s+exists\s+)?(?:only\s+)?(?P<from>{NAME})\s+rename\s+to\s+(?P<to>{NAME})|drop\s+(?:foreign\s+table|table|materialized\s+view|view)\s+(?:if\s+exists\s+)?(?P<gone>{NAME}(?:\s*,\s*{NAME})*))"
    ))
    .expect("valid relation DDL regex literal")
});

/// Every table and view the kernel owns, by lower case name, sorted.
static KERNEL_TABLES: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    let mut tables: BTreeSet<String> = UNREAD.iter().map(|t| (*t).to_string()).collect();
    for migration in crate::db::migrator().iter() {
        if migration.migration_type.is_down_migration() {
            continue;
        }
        apply(&mut tables, migration.sql.as_str());
    }
    tables
});

/// Every table and view the kernel owns, by lower case name, sorted.
pub fn kernel_tables() -> &'static BTreeSet<String> {
    &KERNEL_TABLES
}

/// Whether `table` names one of the kernel's tables or views, in any case,
/// quoting or schema.
pub fn is_kernel_table(table: &str) -> bool {
    KERNEL_TABLES.contains(&bare_name(table).to_ascii_lowercase())
}

/// Whether `table` is a name PostgreSQL or the migration ledger keeps for
/// itself: anything that starts with `pg_` or `_sqlx`, and anything in
/// `information_schema` or a `pg_` schema.
pub fn is_reserved_name(table: &str) -> bool {
    table.split('.').any(|part| {
        let part = unquoted(part).to_ascii_lowercase();
        part.starts_with("pg_") || part.starts_with("_sqlx") || part == "information_schema"
    })
}

/// Strip a schema qualifier and any quoting from a table reference.
pub(super) fn bare_name(table: &str) -> &str {
    unquoted(table.rsplit('.').next().unwrap_or(table))
}

fn unquoted(name: &str) -> &str {
    name.trim().trim_matches('"').trim_matches('`').trim()
}

/// Follow the tables and views `sql` creates, renames and drops, in the order
/// it does so. A temporary table is nobody's: it is gone with its session.
fn apply(tables: &mut BTreeSet<String>, sql: &str) {
    let sql = without_comments(sql);
    let folded = |name: &str| bare_name(name).to_ascii_lowercase();
    for found in RELATION_DDL.captures_iter(&sql) {
        if let Some(made) = found.name("made") {
            if found.name("temp").is_none() {
                tables.insert(folded(made.as_str()));
            }
        } else if let (Some(from), Some(to)) = (found.name("from"), found.name("to")) {
            if tables.remove(&folded(from.as_str())) {
                tables.insert(folded(to.as_str()));
            }
        } else if let Some(gone) = found.name("gone") {
            for name in gone.as_str().split(',') {
                tables.remove(&folded(name));
            }
        }
    }
}

/// `sql` with its `--` and `/* */` comments taken out, string literals kept.
pub(super) fn without_comments(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\'' {
                in_string = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('\'', _) => {
                in_string = true;
                out.push(c);
            }
            ('-', Some('-')) => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for next in chars.by_ref() {
                    if last == '*' && next == '/' {
                        break;
                    }
                    last = next;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn after(sql: &str) -> Vec<String> {
        let mut tables = BTreeSet::new();
        apply(&mut tables, sql);
        tables.into_iter().collect()
    }

    #[test]
    fn it_reads_every_way_a_migration_makes_a_relation() {
        assert_eq!(
            after(
                "-- CREATE TABLE in_a_comment (id int);\n\
                 /* CREATE TABLE in_a_block (id int); */\n\
                 CREATE TABLE a_plain (id int);\n\
                 create unlogged table if not exists b_unlogged (id int);\n\
                 CREATE TABLE public.\"C_Quoted\" (id int);\n\
                 CREATE OR REPLACE VIEW d_view AS SELECT 1;\n\
                 CREATE MATERIALIZED VIEW e_stored AS SELECT 1;\n\
                 CREATE TABLE f_part PARTITION OF a_plain DEFAULT;\n\
                 DO $$ BEGIN CREATE TABLE g_in_a_block (id int); \
                 EXECUTE 'CREATE TABLE h_in_a_string (id int)'; END $$;\n\
                 CREATE TABLE i_from_a_query AS SELECT 1;"
            ),
            [
                "a_plain",
                "b_unlogged",
                "c_quoted",
                "d_view",
                "e_stored",
                "f_part",
                "g_in_a_block",
                "h_in_a_string",
                "i_from_a_query"
            ]
        );
    }

    #[test]
    fn it_follows_renames_and_drops_and_forgets_temporary_tables() {
        assert_eq!(
            after(
                "CREATE TABLE old_name (id int);\n\
                 CREATE TABLE gone_one (id int);\n\
                 CREATE TABLE gone_two (id int);\n\
                 CREATE TABLE comes_back (id int);\n\
                 CREATE TEMP TABLE scratch (id int) ON COMMIT DROP;\n\
                 CREATE TEMPORARY TABLE scratch_two (id int);\n\
                 ALTER INDEX old_name RENAME TO not_a_table;\n\
                 ALTER TABLE old_name RENAME COLUMN a TO b;\n\
                 ALTER TABLE IF EXISTS old_name RENAME TO new_name;\n\
                 DROP TABLE IF EXISTS gone_one, public.gone_two CASCADE;\n\
                 DROP TABLE comes_back;\n\
                 CREATE VIEW comes_back AS SELECT 1;"
            ),
            ["comes_back", "new_name"]
        );
    }

    #[test]
    fn the_kernels_tables_are_its_own_in_any_spelling() {
        for table in [
            "item",
            "ITEM",
            "public.item",
            "\"item\"",
            "public.\"Users\"",
            "comment",
            "gather_query",
            "site_gather_query",
            "site_item_type",
            "item_embeddings",
            "_sqlx_migrations",
        ] {
            assert!(is_kernel_table(table), "{table}");
        }
        for table in [
            "webhook",
            "book_page",
            "external_identity",
            "gather_view",
            "",
        ] {
            assert!(!is_kernel_table(table), "{table}");
        }
    }

    #[test]
    fn the_servers_names_are_reserved_in_any_spelling() {
        for table in [
            "pg_class",
            "PG_Class",
            "pg_catalog.pg_class",
            "pg_catalog.anything",
            "information_schema.tables",
            "\"information_schema\".\"tables\"",
            "_sqlx_migrations",
            "_sqlx_other",
        ] {
            assert!(is_reserved_name(table), "{table}");
        }
        for table in ["item", "page_view", "tables", "sqlx_notes", "a_pg_table"] {
            assert!(!is_reserved_name(table), "{table}");
        }
    }

    #[test]
    fn a_comment_marker_inside_a_string_is_kept() {
        assert_eq!(
            without_comments("SELECT '--x', 1 -- gone\n/* gone */ 2"),
            "SELECT '--x', 1 \n  2"
        );
    }
}
