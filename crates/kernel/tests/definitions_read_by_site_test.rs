#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Definitions that every site has of its own are read for a site (hosted
//! tenancy part S5, `docs/design/hosted-tenancy.md`, "What S5 built").
//!
//! A name alone no longer says which definition is meant: each site may have
//! its own of it. A statement that reads the tables directly answers with the
//! shipped one, or with another site's, and nothing fails until a site changes
//! one. So this test reads the kernel's source and its migrations and refuses
//! every statement over the tables of [`KINDS`] outside a reviewed list, naming
//! the function to use instead.
//!
//! A plugin's raw SQL is not looked at: the host answers its reads of the table
//! with the request's site's rows (`host::sql_scope::read_types_of`).
//!
//! **Another kind of definition** divided the same way is one entry of
//! [`KINDS`]. No database.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

/// A kind of definition every site has of its own.
struct Kind {
    /// The tables that hold it.
    tables: &'static [&'static str],
    /// What to use instead of reading them.
    instead: &'static str,
    /// The migration that divided it: the ones before it are history.
    since: &'static str,
    /// The files whose statements were reviewed: path, how many, and why each
    /// is right although it names no site.
    allowed: &'static [(&'static str, usize, &'static str)],
}

const KINDS: &[Kind] = &[
    Kind {
        tables: &["item_type", "site_item_type"],
        instead: "In SQL over items join `JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE`; \
              for every type a site reads select from `item_types_of(tenant)`. In Rust use \
              `ItemType::find_by_type`, `ItemType::list` or the registry (`content_types()`), \
              and change a type through `ItemType::open_for_write`.",
        since: "20270102074703",
        allowed: &[
            (
                "crates/kernel/src/models/item_type.rs",
                29,
                "the model: the rule itself, its writes and its reads of one table by design, \
                 the comment types of every site for a listing over all of them among them",
            ),
            (
                "crates/kernel/src/content/profile_kind.rs",
                1,
                "which sites read the shared type of profiles: a write of it asks about the people \
                 of each site without a type of its own",
            ),
            (
                "crates/kernel/migrations/20270102195908_comment_link_names.sql",
                7,
                "the trigger on both tables: each row is held to its own site's names of links, and a \
                 deleted copy to the shared row its site reads then",
            ),
            (
                "crates/kernel/migrations/20270102214403_comment_search_entries.sql",
                6,
                "the trigger on both tables that notes what a comment type says anew: a site's own row \
                 for that site, the shared one for each site that has none of its own",
            ),
            (
                "crates/kernel/src/services/catalogue_split.rs",
                8,
                "the first start, which divides the rows between the two tables",
            ),
            (
                "crates/kernel/src/services/site_templates.rs",
                3,
                "whether a site wrote a type itself, and the grants of the sites given a copy",
            ),
            (
                "crates/kernel/src/catalogue.rs",
                2,
                "the main site's definition of each catalogue type beside what is shipped",
            ),
            (
                "crates/kernel/src/config_storage/site.rs",
                1,
                "a site's export: the types it owns, by its tenant id",
            ),
            (
                "crates/kernel/src/plugin/permission_registry.rs",
                1,
                "the type names of every site, for the permissions they make",
            ),
            (
                "crates/kernel/src/services/install.rs",
                1,
                "a fresh install completes the shipped page type before any site has a copy",
            ),
            (
                "crates/kernel/src/services/site_roles.rs",
                1,
                "a new site's roles: it has every shipped type and a copy of every template",
            ),
            (
                "crates/kernel/src/services/tenant_service.rs",
                1,
                "locks the shared types while a site is made",
            ),
            (
                "crates/kernel/src/host/db.rs",
                1,
                "a unit test's plugin statement, which the host answers with the site's types",
            ),
            (
                "crates/kernel/src/host/sql_scope_tests.rs",
                2,
                "the statements the host rewrites to the site's own types",
            ),
            (
                "crates/kernel/migrations/20270102132220_profile_items_type_and_rules.sql",
                5,
                "puts the profile type into the catalogue, and holds both tables to one type of the kind",
            ),
            (
                "crates/kernel-test-common/src/shared_type.rs",
                1,
                "the row of a content type several tests share, which a test makes as shipped",
            ),
            (
                "crates/kernel-test-common/src/lib.rs",
                11,
                "fixtures that put a type and its copies back after a test",
            ),
            (
                "crates/kernel/migrations/20270102190531_search_weights_and_lenses_per_site.sql",
                5,
                "whether a site has the type it weights or draws, checked and locked in a trigger, \
                 and at the upgrade the plugin that brings a type, which is the shared row's",
            ),
            (
                "crates/kernel/src/display/store.rs",
                2,
                "no table: the column item_type of the lens tables, in an ON CONFLICT",
            ),
        ],
    },
    Kind {
        tables: &["search_field_config", "site_search_field_config"],
        instead: "In SQL select from `search_weights_of(site, type)`; in Rust use `search::weights`.",
        since: "20270102190531",
        allowed: &[
            (
                "crates/kernel/src/search/weights.rs",
                18,
                "the model: the rule's callers and the writes of one site's own set",
            ),
            (
                "crates/kernel/src/config_storage/site.rs",
                4,
                "which sites hold the weight of an id, asked for every site at once",
            ),
        ],
    },
    Kind {
        tables: &["lens_config", "site_lens_config"],
        instead: "Use `display::store`: `resolve` for the request's site and `resolve_for` for a \
                  job's.",
        since: "20270102190531",
        allowed: &[
            (
                "crates/kernel/src/display/store.rs",
                11,
                "the registry: what is shipped and each site's own, read apart and put together there",
            ),
            (
                "crates/kernel/src/config_storage/site.rs",
                1,
                "which sites hold the lens of an id, asked for every site at once",
            ),
        ],
    },
    Kind {
        tables: &["gather_query", "site_gather_query"],
        instead: "A site is served its own gathers and the catalogue's, its own first. Use the \
                  registry (`gather().get_query`, `list_queries`), or `gather::store::served_to` \
                  in a command without one; change one through the gather service.",
        since: "20270103020042",
        allowed: &[
            (
                "crates/kernel/src/gather/store.rs",
                15,
                "the model: what is shipped, each site's own by its tenant id, and the rule that \
                 puts the two together",
            ),
            (
                "crates/kernel/src/services/catalogue_split.rs",
                4,
                "the first start, which divides the rows between the two tables",
            ),
            (
                "crates/kernel/src/catalogue.rs",
                2,
                "the main site's definition of each catalogue gather beside what is shipped",
            ),
            (
                "crates/kernel/src/config_storage/site.rs",
                1,
                "which sites have a gather of an id, read with each site",
            ),
        ],
    },
    Kind {
        tables: &["category"],
        instead: "Every site has a category of one machine name. In SQL over tags join \
              `category c ON c.id = i.category_id AND c.tenant_id = i.tenant_id`; find one by its \
              name with `tenant_scope::sql_filter_tenant_strict(\"tenant_id\")`, which means the \
              main site's outside a request. In Rust use `Category::find_by_id`, \
              `Category::list` or the category service (`categories()`).",
        since: "20270102200630",
        allowed: &[
            (
                "crates/kernel/src/models/category.rs",
                11,
                "the model: each names the site, and a tag's category is joined by both",
            ),
            (
                "crates/kernel/src/content/tag_kind.rs",
                6,
                "the tags of one site, whose category is found or joined by site and name, and the \
                 tag type an import gives the category of one site",
            ),
            (
                "crates/kernel/src/services/site_templates.rs",
                5,
                "the main site's categories and the copy of one site, each by its tenant id",
            ),
            (
                "crates/kernel/src/content/owned_vocabulary.rs",
                2,
                "a new vocabulary with its site, and the terms' owners joined by both",
            ),
            (
                "crates/kernel/src/config_storage/site.rs",
                1,
                "which sites have the names of an import, read with each site",
            ),
            (
                "crates/kernel/src/config_storage/yaml.rs",
                3,
                "the names of an import that only other sites have, for a warning; the main \
                 site's, for the command that copies one; and the tag types of the categories of \
                 the one site exported or imported into, read with that site",
            ),
            (
                "crates/kernel/src/host/db.rs",
                2,
                "a unit test's plugin statement, which the host limits to the main site",
            ),
            (
                "crates/kernel/src/host/sql_scope_tests.rs",
                8,
                "the statements the host rewrites to one site's categories",
            ),
            (
                "crates/kernel-test-common/src/own_site.rs",
                1,
                "the cleanup of a test's own site, by its tenant id",
            ),
            (
                "crates/kernel/src/models/stage.rs",
                2,
                "a site's own category of its stages, made with the first and read by its tenant id",
            ),
            (
                "crates/kernel/migrations/20270103044128_site_stages.sql",
                4,
                "the category of the stages of a site that has none yet, by its tenant id: for the \
                 copies, and for one made while the upgrade runs",
            ),
        ],
    },
    Kind {
        tables: &["stage_config", "site_stage"],
        instead: "Live is every site's, and every other stage is one site's. In Rust use `Stage`: \
                  `list_all`, `find_by_id` and `default_of_site` answer for the request's site; \
                  in SQL ask `default_stage_of(site)` where its new content lands.",
        since: "20270103063551",
        allowed: &[
            (
                "crates/kernel/src/models/stage.rs",
                10,
                "the model: the one read of a site's stages, and its writes by a stage's id",
            ),
            (
                "crates/kernel/src/access/files.rs",
                2,
                "the stage of an item, of the item's own site or Live, and its name beside it",
            ),
            (
                "crates/kernel/src/content/item_service.rs",
                1,
                "the stage a file waits on, of the file's own site",
            ),
            (
                "crates/kernel/src/config_storage/direct.rs",
                2,
                "the main site's stages in its import and its reset, by their ids",
            ),
            (
                "crates/kernel/src/config_storage/site.rs",
                1,
                "which sites hold the stage of an id, asked for every site at once",
            ),
            (
                "crates/kernel/src/config_storage/yaml.rs",
                2,
                "the stages of the one site imported into, by its tenant id, and the copies the site of \
                 a stored row has",
            ),
            (
                "crates/kernel/src/stage/review.rs",
                2,
                "the name of the stage under review, which the service found for the site",
            ),
            (
                "crates/kernel/src/stage/undo.rs",
                1,
                "the stage the kernel generated for one undo, by its id",
            ),
        ],
    },
];

/// `text` as the scan reads it: a Rust string continued on the next line is one
/// line, and there are no comments.
fn code_of(text: &str) -> String {
    static CONTINUED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\\n\s*").unwrap());
    let code: String = text
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            !line.starts_with("//") && !line.starts_with("--")
        })
        .collect::<Vec<_>>()
        .join("\n");
    CONTINUED.replace_all(&code, "").into_owned()
}

/// What finds the statements over some tables, made once for all the files.
struct Scan {
    /// The tables' names: code that holds none of them has no such statement, and
    /// that is soon seen.
    names: Vec<String>,
    /// A table's name after a word that takes a table.
    direct: Regex,
    /// A comma before the name is a second table only where a FROM is before it.
    listed: Regex,
}

impl Scan {
    fn over(tables: &[&str]) -> Self {
        let names = tables.join("|");
        Self {
            names: tables.iter().map(|name| name.to_ascii_lowercase()).collect(),
            direct: Regex::new(&format!(
                r#"(?i)(?:\b(?:FROM|JOIN|INTO|UPDATE|USING|TABLE|ON)\s+(?:ONLY\s+)?|,\s*)(?:public\.)?(?:\\?")?(?:{names})(?:\\?")?(?:\s+(?:AS\s+)?[a-z_]+)?\s*(?:$|[\s,;)("])"#
            ))
            .unwrap(),
            listed: Regex::new(r"(?i)\bFROM\b[^;]*$").unwrap(),
        }
    }

    /// The statements of `code` ([`code_of`]) that name one of the tables.
    fn statements(&self, code: &str) -> Vec<String> {
        let lower = code.to_ascii_lowercase();
        if !self.names.iter().any(|name| lower.contains(name)) {
            return Vec::new();
        }
        self.direct
            .find_iter(code)
            // A word of a message is no statement: an UPDATE is followed by SET.
            .filter(|found| {
                let word = found.as_str().trim_start().to_ascii_lowercase();
                !word.starts_with("update") || {
                    let rest = code[found.start()..].split_whitespace().take(5);
                    rest.map(str::to_ascii_lowercase).any(|w| w == "set")
                }
            })
            .filter(|found| {
                !found.as_str().starts_with(',') || {
                    let line = code[..found.start()].rfind('\n').map_or(0, |at| at + 1);
                    self.listed.is_match(&code[line..found.start()])
                }
            })
            .map(|found| found.as_str().split_whitespace().collect::<Vec<_>>().join(" "))
            .collect()
    }
}

/// Every file under `dir` with the extension `ext`.
fn files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, ext, out);
        } else if path.extension().is_some_and(|e| e == ext) {
            out.push(path);
        }
    }
}

#[test]
fn no_code_reads_a_sites_definitions_without_the_site() {
    let root = common::project_root();
    let mut sources = Vec::new();
    for entry in std::fs::read_dir(root.join("crates")).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            files(&src, "rs", &mut sources);
        }
    }
    let mut migrations = Vec::new();
    files(
        &root.join("crates/kernel/migrations"),
        "sql",
        &mut migrations,
    );

    let code: Vec<(&PathBuf, String)> = sources
        .iter()
        .chain(&migrations)
        .map(|path| (path, code_of(&std::fs::read_to_string(path).unwrap())))
        .collect();

    for kind in KINDS {
        let scan = Scan::over(kind.tables);
        let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (path, code) in &code {
            let name = path.file_name().unwrap().to_string_lossy();
            if name.ends_with(".sql") && *name < *format!("{}_~", kind.since) {
                continue;
            }
            let hits = scan.statements(code);
            if !hits.is_empty() {
                let relative = path.strip_prefix(&root).unwrap().display().to_string();
                found.insert(relative, hits);
            }
        }
        let mut problems = Vec::new();
        for (file, hits) in &found {
            let allowed = kind.allowed.iter().find(|(name, ..)| name == file);
            if allowed.map(|(_, n, _)| *n) != Some(hits.len()) {
                problems.push(format!(
                    "{file}: {} (reviewed: {}): {hits:#?}",
                    hits.len(),
                    allowed.map_or(0, |(_, n, _)| *n)
                ));
            }
        }
        for (file, _, why) in kind.allowed {
            assert!(why.len() > 20, "{file} needs a reason a reviewer accepts");
            if !found.contains_key(*file) {
                problems.push(format!("{file}: reviewed, and holds no such statement now"));
            }
        }
        assert!(
            problems.is_empty(),
            "these files read {} without a site. {}\nA statement that is right as it is gets \
             its reason in KINDS in this file.\n{}",
            kind.tables.join(" and "),
            kind.instead,
            problems.join("\n")
        );
    }
}

/// The scan sees what it is there to see.
#[test]
fn the_scan_finds_a_read_however_it_is_written() {
    let scan = Scan::over(&["item_type", "site_item_type"]);
    let statements = |sql: &str| scan.statements(&code_of(sql));
    for sql in [
        r#"query("SELECT label FROM item_type WHERE type = $1")"#,
        "query(\"SELECT 1 FROM item i \\\n     JOIN item_type t ON t.type = i.type\")",
        r#"query("SELECT 1 FROM item i, item_type t WHERE t.type = i.type")"#,
        r#"query("UPDATE site_item_type SET label = $1")"#,
        r#"query("SELECT 1 FROM public.\"item_type\"")"#,
        "query(\"SELECT 1\n    FROM\n    item_type\n\")",
    ] {
        assert_eq!(statements(sql).len(), 1, "{sql}");
    }
    for sql in [
        r#"query("SELECT t.label FROM item i JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE")"#,
        r#"query("SELECT * FROM item_types_of($1)")"#,
        r#"query("SELECT item_type, field FROM item_field_index WHERE item_type = $1")"#,
        "// SELECT 1 FROM item_type",
        "fn f(id: Uuid, item_type: &str)",
    ] {
        assert!(statements(sql).is_empty(), "{sql}");
    }
}
