#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The purge coverage guard (B644): every source file of the kernel that
//! writes a table the public pages are built from records a purge of the
//! pages it changes, or is on the reviewed allowlist below with the reason it
//! need not.
//!
//! **Adding a write to one of [`PUBLIC_TABLES`]?** Purge what it changes right
//! after it commits: `edge_cache::purge(tags)` (the site it is made on),
//! `edge_cache::purge_in(scope, tags)` (another site, or every site), or one
//! of the helpers that do (`site_config::purge_for_key`, the item service's
//! `invalidate`, `menu::invalidate_config_menus`). The tags are listed in
//! `docs/deployment/cdn.md`, "What a write purges". A file that writes only
//! what no public page shows goes on [`REVIEWED`] with the reason.
//!
//! The guard reads the source, as `tools_coverage_test` does: a file writes a
//! table when one of its string literals says `INSERT INTO`, `UPDATE` or
//! `DELETE FROM` it (the SQL the kernel runs is written out, never built),
//! and it purges when it names one of [`PURGES`]. A file on the allowlist
//! that no longer writes such a table, or now purges, fails too, so the list
//! stays the files that need it.
//!
//! No database.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The tables an anonymous page is built from: what it shows (items, their
/// revisions, translations, counts and references, comments, categories and
/// tags, files, accounts' names), how it is drawn (types, lenses, gathers,
/// text formats, themes, tiles, menus, aliases, languages, settings) and who
/// may see it (the roles' permissions).
const PUBLIC_TABLES: &[&str] = &[
    "category",
    "category_tag",
    "category_tag_hierarchy",
    "comment",
    "file_managed",
    "gather_view",
    "item",
    "item_aggregate",
    "item_reference",
    "item_revision",
    "item_tag_index",
    "item_translation",
    "item_type",
    "language",
    "lens_config",
    "menu",
    "menu_link",
    "role_permissions",
    "site_config",
    "site_lens_config",
    "site_static_file",
    "site_theme_live",
    "text_format",
    "tile",
    "tile_placement",
    "url_alias",
    "users",
    "vote_aggregate",
    "vote_reaction_count",
];

/// What a file names when it purges the pages its writes change.
const PURGES: &[&str] = &[
    "edge_cache::purge",
    "purge_in(",
    "purge_everything",
    "purge_for_key",
    "invalidate_config_menus",
    "MenuLink::led",
    "self.invalidate(",
    "clear_everywhere",
    "roles_changed",
    "account_shown_changed",
    "aliases_changed",
];

/// The files that write a public table and purge nothing themselves, each
/// with the reason (reviewed, B644). A new entry needs the same review.
const REVIEWED: &[(&str, &str)] = &[
    (
        "aggregate/media_uses.rs",
        "in its callers' transactions (item writes, which purge); a file a CDN keeps: docs/deployment/cdn.md",
    ),
    (
        "aggregate/tag_index.rs",
        "rows move inside item writes, whose writers purge; a rebuild purges everything (aggregate/mod.rs)",
    ),
    (
        "content/item_alias.rs",
        "written by item saves; the item service purges `site` when an alias changes",
    ),
    (
        "content/media.rs",
        "inside item saves (purged), a stage publish (purges everything) and config import (the CLI clears)",
    ),
    (
        "content/menu_tree.rs",
        "moves children for link deletes, which call menu::invalidate_config_menus",
    ),
    (
        "content/owned_vocabulary.rs",
        "a new vocabulary has no tags: only the JSON API and owner pages behind sign in list it",
    ),
    (
        "content/profile_kind.rs",
        "for UserService::delete_account, which purges everything of the account's site",
    ),
    (
        "cron/tasks.rs",
        "deletes temporary uploads (status 0), which no item shows",
    ),
    (
        "file/site_static.rs",
        "only `trovato site static import`; a static answer is not HTML and is never stored",
    ),
    (
        "gather/field_index.rs",
        "fills `filter_values`, a copy of `fields` a gather reads the same answer from",
    ),
    (
        "generate.rs",
        "only `trovato generate`, which ends with bump_from_cli: cache::clear_everywhere",
    ),
    ("host/sql_guard.rs", "SQL only in its unit tests"),
    (
        "host/sql_scope_tests.rs",
        "a unit test module (host/sql_scope.rs includes it under cfg(test))",
    ),
    (
        "import/alias.rs",
        "only through import::import_from, which purges everything after its commit",
    ),
    (
        "import/file.rs",
        "only through import::import_from, which purges everything after its commit",
    ),
    (
        "import/item.rs",
        "only through import::import_from, which purges everything after its commit",
    ),
    (
        "models/api_token.rs",
        "writes `users` only in its unit tests",
    ),
    (
        "models/category.rs",
        "for CategoryService, which purges `site` after each write (gather/category_service.rs)",
    ),
    (
        "models/comment.rs",
        "for delete_account (purges the account's site) and `trovato domain rewrite-links` (clears)",
    ),
    (
        "models/item_type.rs",
        "for the type service and the plugin type registry, which purge (content/type_registry.rs)",
    ),
    (
        "models/menu.rs",
        "for services/menu_edit.rs, which calls menu::invalidate_config_menus after each write",
    ),
    (
        "models/menu_link_store.rs",
        "MenuLink::written and led call menu::invalidate_config_menus; import and publish purge all",
    ),
    (
        "models/role.rs",
        "for RoleService, whose grant changes purge `site` (services/role.rs)",
    ),
    (
        "models/stage.rs",
        "for StageService::update_stage, which purges every site (stage/mod.rs)",
    ),
    (
        "models/tile_placement.rs",
        "for TilePlacementService, whose written() purges `site`",
    ),
    (
        "models/tile_store.rs",
        "for TileService and TilePlacementService (purge `site`) and site menus (invalidate_config_menus)",
    ),
    (
        "models/user.rs",
        "for UserService: updated() purges the account's tag, delete_account its site",
    ),
    (
        "plugin/permission_registry.rs",
        "at start, drops grants of a freed permission that only its new owner reads",
    ),
    (
        "services/ai_token_budget.rs",
        "sets only `users.data.ai_budget_overrides`, which no page reads",
    ),
    (
        "services/anonymous_release.rs",
        "for UserService::delete_account, which purges everything of the account's site",
    ),
    (
        "services/catalogue_split.rs",
        "a one time split at first start, before any request is served",
    ),
    (
        "services/domain_rewrite.rs",
        "only `trovato domain rewrite-links`, which ends with bump_from_cli: cache::clear_everywhere",
    ),
    (
        "services/install.rs",
        "runs once at install, before any page is stored",
    ),
    (
        "services/user_erasure.rs",
        "for UserService::delete_account, which purges everything of the account's site",
    ),
    (
        "stage/execute.rs",
        "writes for a stage publish; after_publish_commit purges everything (stage/mod.rs)",
    ),
    (
        "stage/hosted.rs",
        "moves for a publish (purges everything) and for item and menu link moves, which purge",
    ),
    (
        "stage/undo.rs",
        "writes only the undo's new stage, never Live; publishing it purges everything",
    ),
    (
        "theme/site_theme.rs",
        "every caller purges `site` (theme::choice::announce, theme/registry.rs)",
    ),
    (
        "votes/kinds.rs",
        "only `trovato config import`, which ends with bump_from_cli: cache::clear_everywhere",
    ),
    (
        "votes/store.rs",
        "for votes::service cast and retract, whose after_commit purges the item",
    ),
];

fn src() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read the source directory") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The source before its `#[cfg(test)]` module, if it has one (attributes may
/// stand between the two): a unit test's writes are its fixtures, not the
/// kernel's.
fn production(text: &str) -> &str {
    let mut from = 0;
    while let Some(at) = text[from..].find("\n#[cfg(test)]\n") {
        let start = from + at;
        let rest = &text[start + "\n#[cfg(test)]\n".len()..];
        let module = rest
            .lines()
            .find(|line| !line.trim_start().starts_with("#["))
            .is_some_and(|line| line.starts_with("mod ") || line.starts_with("pub mod "));
        if module {
            return &text[..start];
        }
        from = start + 1;
    }
    text
}

/// The public tables `text` writes in its SQL, which the kernel writes with
/// its keywords in capitals (a log line's "update comment" is no write).
fn written_tables(text: &str) -> BTreeSet<&'static str> {
    let mut written = BTreeSet::new();
    for table in PUBLIC_TABLES {
        for verb in ["INSERT INTO ", "UPDATE ", "DELETE FROM "] {
            let needle = format!("{verb}{table}");
            let mut from = 0;
            while let Some(at) = text[from..].find(&needle) {
                let end = from + at + needle.len();
                let next = text[end..].chars().next();
                // The whole name: `item` is not `item_type`.
                if next.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_')) {
                    written.insert(*table);
                    break;
                }
                from = end;
            }
        }
    }
    written
}

fn relative(path: &Path) -> String {
    path.strip_prefix(src())
        .expect("under src")
        .to_string_lossy()
        .replace('\\', "/")
}

/// Every file that writes a public table, with the tables, and whether it
/// purges.
fn scan() -> BTreeMap<String, (BTreeSet<&'static str>, bool)> {
    let mut files = Vec::new();
    rust_files(&src(), &mut files);
    let mut found = BTreeMap::new();
    for path in files {
        let text = std::fs::read_to_string(&path).expect("read a source file");
        let text = production(&text);
        let tables = written_tables(text);
        if tables.is_empty() {
            continue;
        }
        let purges = PURGES.iter().any(|p| text.contains(p));
        found.insert(relative(&path), (tables, purges));
    }
    found
}

#[test]
fn every_write_to_a_public_table_purges_or_is_reviewed() {
    let found = scan();
    let reviewed: BTreeMap<&str, &str> = REVIEWED.iter().copied().collect();
    let mut problems = Vec::new();
    for (file, (tables, purges)) in &found {
        match (purges, reviewed.get(file.as_str())) {
            (false, None) => problems.push(format!(
                "{file} writes {tables:?} and purges no page: purge what it changes after it \
                 commits (see this file's module docs), or add it to REVIEWED with the reason \
                 no public page shows it"
            )),
            (true, Some(_)) => problems.push(format!("{file} purges now: take it off REVIEWED")),
            _ => {}
        }
    }
    for (file, reason) in REVIEWED {
        assert!(
            !reason.trim().is_empty(),
            "{file} is reviewed with no reason"
        );
        if !found.contains_key(*file) {
            problems.push(format!(
                "{file} writes no public table any more: take it off REVIEWED"
            ));
        }
    }
    assert!(problems.is_empty(), "\n{}\n", problems.join("\n"));
}

/// The scan finds what it is for: a write the guard must see is seen, and a
/// longer name is not taken for a shorter one.
#[test]
fn the_scan_reads_writes_and_whole_names() {
    assert_eq!(
        written_tables("sqlx::query(\"UPDATE item SET title = $1\")"),
        BTreeSet::from(["item"])
    );
    assert_eq!(
        written_tables("\"INSERT INTO item_type (type) VALUES ($1)\""),
        BTreeSet::from(["item_type"])
    );
    assert!(written_tables("\"DELETE FROM item_embeddings WHERE\"").is_empty());
    assert!(written_tables("\"SELECT * FROM item\"").is_empty());
    let found = scan();
    assert!(
        found
            .get("file/service.rs")
            .is_some_and(|(tables, purges)| tables.contains("file_managed") && *purges),
        "{:?}",
        found.get("file/service.rs")
    );
}
