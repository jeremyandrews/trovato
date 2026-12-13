//! The Inventory as code (hosted tenancy part S3,
//! `docs/design/hosted-tenancy.md`, "Inventory" and "Tables").
//!
//! [`TABLES`] names every table a kernel or in tree plugin migration
//! creates, with its [`TableKind`], the [`ExportKey`] that says how a move
//! finds a blog's rows, the violation it carries (if any) and which of the
//! hand kept lists in [`crate::tenant_scope`] it belongs to. [`EXPORT_ORDER`]
//! is the order the move writes the blog and both tables in: parents before
//! children.
//!
//! A test reads every migration file and fails, naming the table, when a
//! migration creates a table this registry does not name or the registry
//! names a table no migration creates.
//!
//! **To add a table:** add a [`TableEntry`] to [`TABLES`] (kept sorted by
//! name), add it to [`EXPORT_ORDER`] if it is `Blog` or `Both`, and add its
//! row to the `### Tables` table under `## Inventory` in
//! `docs/design/hosted-tenancy.md`.

/// Whose rows a table holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    /// Every row is one blog's data.
    Blog,
    /// A blog's rows are its data; the network's rows are the operator's.
    Both,
    /// The install's own, never exported.
    Operator,
    /// A table of a test plugin under `plugins/test_*`, never on an install.
    Fixture,
}

/// How a move finds a blog's rows in a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKey {
    /// The table's own `tenant_id`.
    OwnTenantId,
    /// `tenant_id`, a column the table does not have yet.
    OwnTenantIdToAdd,
    /// `tenant_id` plus the `uri` prefix (files).
    OwnTenantIdAndPrefix,
    /// The `id` of the blog itself (the `tenant` table).
    OwnId,
    /// A join to an item.
    ViaItem,
    /// A join to an item or a comment.
    ViaItemOrComment,
    /// A join to an account.
    ViaUser,
    /// A join to an account, secrets hashed again on the target.
    ViaUserRehashed,
    /// A join to an account, secrets sealed again on the target.
    ViaUserResealed,
    /// A join to a role.
    ViaRole,
    /// A join to a group.
    ViaGroup,
    /// A join to a stage.
    ViaStage,
    /// A join to an assistant conversation.
    ViaConversation,
    /// Derived: built again on the target.
    Rebuilt,
    /// Transient (queues, outboxes, tokens, locks): drained or reissued.
    NotExported,
    /// Code shipped: compared by catalogue hash.
    CatalogueHash,
    /// Not exported and not a blog's: operator or fixture tables.
    None,
}

/// Which hand kept lists in [`crate::tenant_scope`] a table is a member of.
#[derive(Debug, Clone, Copy)]
pub struct Lists {
    /// Member of `PER_BLOG_TABLES`.
    pub per_blog: bool,
    /// Member of `BLOG_TAGGED_TABLES`.
    pub blog_tagged: bool,
    /// Member of `PLUGIN_BLOG_TABLES`.
    pub plugin_blog: bool,
    /// Member of `KERNEL_WRITTEN_TABLES`.
    pub kernel_written: bool,
    /// Member of `NETWORK_ONLY_TABLES`.
    pub network_only: bool,
}

/// One table of the Inventory.
#[derive(Debug, Clone, Copy)]
pub struct TableEntry {
    /// The table's name.
    pub name: &'static str,
    /// Whose rows it holds.
    pub kind: TableKind,
    /// How a move finds a blog's rows.
    pub export: ExportKey,
    /// The violation id (`V7`) the design's "Violations" names for it.
    pub violation: Option<&'static str>,
    /// The hand kept lists it is in.
    pub lists: Lists,
}

/// Every table, sorted by name.
pub const TABLES: &[TableEntry] = &[
];

/// The `Blog` and `Both` tables in the order a move writes them: a table
/// follows every table its foreign keys reference.
pub const EXPORT_ORDER: &[&str] = &[
];

/// Foreign keys the order may not honour because the column is nullable
/// and set after both tables exist: `item.current_revision_id` references
/// `item_revision`, which references `item`.
pub const DEFERRED_REFERENCES: &[(&str, &str)] = &[("item", "item_revision")];

/// The registry entry of `table`, if it is named.
pub fn entry(table: &str) -> Option<&'static TableEntry> {
    TABLES.iter().find(|entry| entry.name == table)
}

/// How many tables of `kind` the registry names.
pub fn count(kind: TableKind) -> usize {
    TABLES.iter().filter(|entry| entry.kind == kind).count()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::tenant_scope::{
        BLOG_TAGGED_TABLES, KERNEL_WRITTEN_TABLES, NETWORK_ONLY_TABLES, PER_BLOG_TABLES,
        PLUGIN_BLOG_TABLES,
    };
    use regex::Regex;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    /// Every migration file, kernel first then plugins, each group in file
    /// name order (the order they run in).
    fn migration_files() -> Vec<PathBuf> {
        let kernel = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let mut files = sql_files(&kernel);
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&plugins)
            .expect("plugins directory")
            .map(|e| e.expect("entry").path().join("migrations"))
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            files.extend(sql_files(&dir));
        }
        files
    }

    fn sql_files(dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("migrations directory")
            .map(|e| e.expect("entry").path())
            .filter(|p| p.extension().is_some_and(|e| e == "sql"))
            .collect();
        files.sort();
        files
    }

    fn source(path: &Path) -> String {
        let text = std::fs::read_to_string(path).expect("migration file");
        let comments = Regex::new(r"(?s)/\*.*?\*/|--[^\n]*").expect("regex");
        // `gather_view` was renamed `gather_query` once; keep the later name.
        comments
            .replace_all(&text, "")
            .replace("gather_view", "gather_query")
    }

    /// The tables the migrations leave behind (created, minus dropped,
    /// renames followed) and the tables each references.
    fn scan() -> (BTreeSet<String>, BTreeMap<String, BTreeSet<String>>) {
        let create =
            Regex::new(r#"(?i)create\s+table\s+(?:if\s+not\s+exists\s+)?"?(\w+)"?\s*\("#)
                .expect("regex");
        let drop = Regex::new(r#"(?i)drop\s+table\s+(?:if\s+exists\s+)?([^;]+);"#).expect("regex");
        let rename = Regex::new(
            r#"(?i)alter\s+table\s+(?:if\s+exists\s+)?"?(\w+)"?\s+rename\s+to\s+"?(\w+)""#,
        )
        .expect("regex");
        let alter = Regex::new(
            r#"(?i)alter\s+table\s+(?:if\s+exists\s+)?(?:only\s+)?"?(\w+)"?\s+([^;]*);"#,
        )
        .expect("regex");
        let references = Regex::new(r#"(?i)references\s+"?(\w+)""#).expect("regex");
        let mut live = BTreeSet::new();
        let mut refs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for file in migration_files() {
            let text = source(&file);
            for caps in create.captures_iter(&text) {
                let name = caps[1].to_ascii_lowercase();
                live.insert(name.clone());
                let start = caps.get(0).expect("match").end();
                let mut depth = 1usize;
                let mut end = start;
                for (i, c) in text[start..].char_indices() {
                    match c {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = start + i;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                for r in references.captures_iter(&text[start..end]) {
                    refs.entry(name.clone())
                        .or_default()
                        .insert(r[1].to_ascii_lowercase());
                }
            }
            for caps in drop.captures_iter(&text) {
                for t in caps[1].split(',') {
                    if let Some(t) = t.split_whitespace().next() {
                        live.remove(&t.trim_matches('"').to_ascii_lowercase());
                    }
                }
            }
            for caps in rename.captures_iter(&text) {
                let (from, to) = (caps[1].to_ascii_lowercase(), caps[2].to_ascii_lowercase());
                if live.remove(&from) {
                    live.insert(to);
                }
            }
            for caps in alter.captures_iter(&text) {
                for r in references.captures_iter(&caps[2]) {
                    refs.entry(caps[1].to_ascii_lowercase())
                        .or_default()
                        .insert(r[1].to_ascii_lowercase());
                }
            }
        }
        (live, refs)
    }

    #[test]
    fn every_table_a_migration_creates_is_in_the_registry() {
        let (live, _) = scan();
        let missing: Vec<&String> = live.iter().filter(|t| entry(t).is_none()).collect();
        assert!(
            missing.is_empty(),
            "a migration creates {} table(s) the registry does not name: {missing:?}. \
             Add each to TABLES (and EXPORT_ORDER if it is Blog or Both) in \
             crates/kernel/src/tenant_scope/inventory.rs, and add its row to the Inventory's \
             `### Tables` in docs/design/hosted-tenancy.md",
            missing.len()
        );
    }

    #[test]
    fn every_table_in_the_registry_is_created_by_a_migration() {
        let (live, _) = scan();
        let stale: Vec<&str> = TABLES
            .iter()
            .map(|e| e.name)
            .filter(|t| !live.contains(*t))
            .collect();
        assert!(
            stale.is_empty(),
            "the registry names {} table(s) no migration creates: {stale:?}. Remove each from \
             TABLES and EXPORT_ORDER in crates/kernel/src/tenant_scope/inventory.rs and from the \
             Inventory's `### Tables` in docs/design/hosted-tenancy.md",
            stale.len()
        );
    }

    #[test]
    fn the_registry_is_sorted_and_names_each_table_once() {
        let names: Vec<&str> = TABLES.iter().map(|e| e.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(names, sorted, "TABLES must be sorted by name, no repeats");
    }

    #[test]
    fn the_export_order_holds_the_blog_and_both_tables_parents_first() {
        let (_, refs) = scan();
        let exported: BTreeSet<&str> = TABLES
            .iter()
            .filter(|e| matches!(e.kind, TableKind::Blog | TableKind::Both))
            .map(|e| e.name)
            .collect();
        let ordered: BTreeSet<&str> = EXPORT_ORDER.iter().copied().collect();
        assert_eq!(
            EXPORT_ORDER.len(),
            ordered.len(),
            "EXPORT_ORDER repeats a table"
        );
        assert_eq!(
            exported, ordered,
            "EXPORT_ORDER must hold exactly the Blog and Both tables"
        );
        let position: BTreeMap<&str, usize> = EXPORT_ORDER
            .iter()
            .enumerate()
            .map(|(i, t)| (*t, i))
            .collect();
        let mut late = Vec::new();
        for table in EXPORT_ORDER {
            for target in refs.get(*table).into_iter().flatten() {
                if target == table || DEFERRED_REFERENCES.contains(&(*table, target.as_str())) {
                    continue;
                }
                if let Some(at) = position.get(target.as_str())
                    && *at > position[table]
                {
                    late.push(format!("{table} references {target}"));
                }
            }
        }
        assert!(
            late.is_empty(),
            "EXPORT_ORDER puts a table before the table it references: {late:?}"
        );
    }

    fn flagged(pick: fn(&Lists) -> bool) -> BTreeSet<&'static str> {
        TABLES
            .iter()
            .filter(|e| pick(&e.lists))
            .map(|e| e.name)
            .collect()
    }

    #[test]
    fn the_hand_kept_lists_match_the_registry() {
        let cases: [(&str, &[&str], BTreeSet<&str>); 5] = [
            ("PER_BLOG_TABLES", PER_BLOG_TABLES, flagged(|l| l.per_blog)),
            (
                "BLOG_TAGGED_TABLES",
                BLOG_TAGGED_TABLES,
                flagged(|l| l.blog_tagged),
            ),
            (
                "PLUGIN_BLOG_TABLES",
                PLUGIN_BLOG_TABLES,
                flagged(|l| l.plugin_blog),
            ),
            (
                "KERNEL_WRITTEN_TABLES",
                KERNEL_WRITTEN_TABLES,
                flagged(|l| l.kernel_written),
            ),
            (
                "NETWORK_ONLY_TABLES",
                NETWORK_ONLY_TABLES,
                flagged(|l| l.network_only),
            ),
        ];
        for (name, list, from_registry) in cases {
            let members: BTreeSet<&str> = list.iter().copied().collect();
            assert_eq!(members.len(), list.len(), "{name} repeats a table");
            assert_eq!(
                members, from_registry,
                "{name} and the registry's flags disagree"
            );
        }
    }

    #[test]
    fn the_registry_counts_are_the_designs_with_its_corrections() {
        // The design's Inventory said 82 blog, 17 both, 15 operator and 9
        // fixtures; `item_embed_state` (plugin `trovato_semantic`) is the
        // one blog table added since it was written.
        assert_eq!(count(TableKind::Blog), 83);
        assert_eq!(count(TableKind::Both), 17);
        assert_eq!(count(TableKind::Operator), 15);
        assert_eq!(count(TableKind::Fixture), 9);
    }
}
