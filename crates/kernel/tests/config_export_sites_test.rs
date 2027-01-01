#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `trovato config export` without `--site` on an install of several sites
//! (hosted tenancy part S8, `docs/design/hosted-tenancy.md`, "What S8 built").
//!
//! It writes the main site's rows of every kind, so that a fresh install takes the
//! set, and says of each other site how to export it. An install of one site
//! exports what it always did.
//!
//! Every test has databases of its own. Requires Postgres.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config_storage::yaml::{self as config_yaml, ConfigOpResult};
use trovato_kernel::config_storage::{DirectConfigStorage, PluginConfigSet};
use trovato_kernel::file::{FileService, LocalFileStorage};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tenant_scope;
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// The plugin whose table the sets hold a row of.
const PLUGIN: &str = "trovato_redirects";

/// An install of its own: a migrated database and a folder for its files.
struct Install {
    db: ScratchDb,
    files: tempfile::TempDir,
}

impl Install {
    async fn new(label: &str) -> Self {
        let db = ScratchDb::create(label).await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("migrate");
        // The second language, for a translation.
        sqlx::query(
            "INSERT INTO language (id, label, weight, is_default, direction) \
             VALUES ('fr', 'French', 1, false, 'ltr') ON CONFLICT (id) DO NOTHING",
        )
        .execute(db.pool())
        .await
        .expect("a second language");
        Self {
            db,
            files: tempfile::tempdir().unwrap(),
        }
    }

    fn pool(&self) -> &PgPool {
        self.db.pool()
    }

    /// The config storage the command line builds.
    async fn storage(&self) -> DirectConfigStorage {
        let files = FileService::new(
            self.pool().clone(),
            Arc::new(LocalFileStorage::new(self.files.path(), "/files")),
        );
        let plugins = common::project_root().join("plugins");
        DirectConfigStorage::new(self.pool().clone())
            .with_files(Arc::new(files))
            .with_plugins(PluginConfigSet::discover(&[plugins]).await)
    }

    /// `trovato config import <dir>`, with `--site <site>` when given.
    async fn import(&self, dir: &Path, site: Option<&str>) -> anyhow::Result<ConfigOpResult> {
        let storage = self.storage().await;
        let run = config_yaml::import_config(&storage, self.pool(), dir, false);
        match site {
            Some(site) => {
                let scope = tenant_scope::of_site(self.pool(), site).await?;
                tenant_scope::scope(scope, Box::pin(run)).await
            }
            None => Box::pin(run).await,
        }
    }

    /// `trovato config export`, with `--site <site>` when given: what it says,
    /// and the bytes of every file it wrote by path.
    async fn export(&self, site: Option<&str>) -> (ConfigOpResult, BTreeMap<String, Vec<u8>>) {
        let out = tempfile::tempdir().unwrap();
        let storage = self.storage().await;
        let run = config_yaml::export_config(&storage, self.pool(), out.path(), false);
        let done = match site {
            Some(site) => {
                let scope = tenant_scope::of_site(self.pool(), site).await.unwrap();
                tenant_scope::scope(scope, Box::pin(run)).await
            }
            None => Box::pin(run).await,
        }
        .expect("export");
        (done, read_files(out.path()))
    }

    async fn site(&self, name: &str) {
        trovato_kernel::services::tenant_service::create_site_with_new_owner(
            self.pool(),
            name,
            name,
            "owner",
            &format!("owner@{name}.example.com"),
            Some("w2-test.invalid"),
            Some("network.w2-test.invalid"),
            None,
        )
        .await
        .expect("a site");
    }
}

fn read_files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = path.strip_prefix(dir).unwrap().to_string_lossy().into();
                files.insert(name, std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn write_files(files: &BTreeMap<String, Vec<u8>>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in files {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    dir
}

/// A set with one row of every kind a site stores, each marked `of <mark>`, and
/// the names of its files.
fn a_set_of(mark: &str) -> (tempfile::TempDir, Vec<String>) {
    let ids: Vec<Uuid> = (0..9).map(|_| Uuid::now_v7()).collect();
    let [item, tag, child, alias, link, tile, file, redirect, weight] = ids[..] else {
        unreachable!()
    };
    let (kind, of) = (format!("w2_{mark}"), format!("of {mark}"));
    let at = 1_767_225_600;
    let rows: Vec<(String, Value)> = vec![
        (
            format!("item_type.{kind}.yml"),
            json!({ "type": kind, "label": of, "description": null, "has_title": true,
                    "title_label": null, "plugin": "core", "settings": { "fields": [
                        { "field_name": "field_note", "field_type": { "Text": { "max_length": null } },
                          "label": "Note", "translatable": true },
                        { "field_name": "field_topic", "label": "Topic",
                          "field_type": { "RecordReference": "category_term" } }] } }),
        ),
        (
            format!("search_field_config.{weight}.yml"),
            json!({ "id": weight, "bundle": kind, "field_name": "field_note", "weight": "A" }),
        ),
        (
            format!("lens.{kind}.card.yml"),
            json!({ "item_type": kind, "lens": "card", "fields": [{ "field": "field_note" }] }),
        ),
        (
            format!("text_format.{kind}.yml"),
            json!({ "format": kind, "name": of, "weight": 0, "filter": "html",
                    "allowed_tags": ["p"], "allowed_attributes": {},
                    "convert_newlines": false, "convert_urls": false }),
        ),
        (
            format!("category.{kind}.yml"),
            json!({ "id": kind, "label": of, "description": null, "hierarchy": 2, "weight": 0 }),
        ),
        (
            format!("tag.{tag}.yml"),
            json!({ "id": tag, "category_id": kind, "label": format!("Parent {of}"),
                    "description": null, "slug": "parent", "weight": 0, "created": at,
                    "changed": at }),
        ),
        (
            format!("tag.{child}.yml"),
            json!({ "id": child, "category_id": kind, "label": format!("Child {of}"),
                    "description": null, "slug": "child", "weight": 0, "created": at,
                    "changed": at, "parents": [tag] }),
        ),
        (
            format!("gather_query.{kind}.yml"),
            json!({ "query_id": kind, "label": of, "description": null,
                    "definition": { "base_table": "item", "item_type": kind },
                    "display": { "format": "list", "items_per_page": 5 }, "plugin": "core" }),
        ),
        (
            format!("url_alias.{alias}.yml"),
            json!({ "id": alias, "source": format!("/item/{item}"), "alias": format!("/{kind}"),
                    "language": "en", "stage_id": LIVE_STAGE_ID, "created": at, "changed": at }),
        ),
        (
            format!("file.{file}.yml"),
            json!({ "id": file, "filename": format!("{kind}.txt"), "filemime": "text/plain",
                    "path": format!("files/{kind}.txt") }),
        ),
        (
            format!("item.{item}.yml"),
            json!({ "id": item, "type": kind, "title": of, "language": "en", "status": 1,
                    "promote": false, "sticky": false, "created": at, "changed": at,
                    "fields": { "field_note": format!("A note {of}"), "field_topic": child } }),
        ),
        (
            format!("item_translation.{item}.fr.yml"),
            json!({ "item_id": item, "language": "fr", "title": format!("Traduit {of}"),
                    "fields": { "field_note": "Une note" }, "status": 1 }),
        ),
        (
            format!("menu.{kind}.yml"),
            json!({ "name": kind, "label": of, "description": null, "max_depth": 9,
                    "link_types": [], "settings": {} }),
        ),
        (
            format!("menu_link.{link}.yml"),
            json!({ "id": link, "menu_name": kind, "path": format!("/item/{item}"), "title": of,
                    "weight": 0, "hidden": false, "plugin": "core", "stage_id": LIVE_STAGE_ID,
                    "created": at, "changed": at }),
        ),
        (
            format!("tile.{tile}.yml"),
            json!({ "id": tile, "machine_name": kind, "label": of, "region": "sidebar_first",
                    "tile_type": "static", "config": { "body": of }, "visibility": {},
                    "weight": 0, "status": 1, "plugin": "core", "stage_id": LIVE_STAGE_ID,
                    "created": at, "changed": at }),
        ),
        (
            "variable.site_name.yml".to_string(),
            json!({ "key": "site_name", "value": of }),
        ),
        (
            format!("redirect.{redirect}.yml"),
            json!({ "id": redirect, "source": format!("/old-{kind}"),
                    "destination": format!("/{kind}"), "status_code": 301, "language": "en",
                    "created": at }),
        ),
    ];
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("files")).unwrap();
    std::fs::write(
        dir.path().join(format!("files/{kind}.txt")),
        format!("Bytes {of}"),
    )
    .unwrap();
    let mut names = Vec::new();
    for (name, content) in rows {
        std::fs::write(dir.path().join(&name), content.to_string()).unwrap();
        names.push(name);
    }
    (dir, names)
}

/// The install both tests start from: the main site with a row of every kind.
async fn main_with_content(label: &str) -> (Install, Vec<String>) {
    let install = Install::new(label).await;
    let (set, names) = a_set_of("main");
    std::fs::write(
        set.path().join(format!("plugin_status.{PLUGIN}.yml")),
        json!({ "name": PLUGIN, "enabled": true }).to_string(),
    )
    .unwrap();
    install
        .import(set.path(), None)
        .await
        .unwrap_or_else(|e| panic!("the main site's set: {e:#}"));
    (install, names)
}

/// The files of a set whose text says `of <mark>`, or whose name does.
fn marked(files: &BTreeMap<String, Vec<u8>>, mark: &str) -> Vec<String> {
    let (text, name) = (format!("of {mark}"), format!("w2_{mark}"));
    files
        .iter()
        .filter(|(file, bytes)| {
            let body = String::from_utf8_lossy(bytes);
            file.contains(&name) || body.contains(&text) || body.contains(&name)
        })
        .map(|(file, _)| file.clone())
        .collect()
}

/// Without `--site` the set is the main site's, whatever other sites hold: the
/// same bytes as before they had anything, and an empty install takes it. Each
/// other site is named once, with the command that exports it, and that command's
/// scope exports its rows.
#[tokio::test(flavor = "multi_thread")]
async fn an_export_without_a_site_is_the_main_sites_and_loads_into_an_empty_install() {
    let (install, names) = main_with_content("w2_two").await;
    let (alone, before) = install.export(None).await;
    for name in &names {
        assert!(before.contains_key(name), "{name} is not in {before:?}");
    }
    assert!(alone.warnings.is_empty(), "{:?}", alone.warnings);

    install.site("harbour").await;
    install.site("quiet").await;
    let (set, theirs) = a_set_of("harbour");
    install
        .import(set.path(), Some("harbour"))
        .await
        .unwrap_or_else(|e| panic!("the other site's set: {e:#}"));

    let (said, after) = install.export(None).await;
    assert_eq!(marked(&after, "harbour"), Vec::<String>::new());
    assert_eq!(
        after.keys().collect::<Vec<_>>(),
        before.keys().collect::<Vec<_>>()
    );
    for (name, bytes) in &before {
        assert!(
            after[name] == *bytes,
            "{name} changed: {} was {}",
            String::from_utf8_lossy(&after[name]),
            String::from_utf8_lossy(bytes)
        );
    }
    assert_eq!(said.warnings.len(), 2, "{:?}", said.warnings);
    for (line, site) in said.warnings.iter().zip(["harbour", "quiet"]) {
        assert!(
            line.contains("trovato config export ") && line.contains(&format!("--site {site}`")),
            "it names the command: {line}"
        );
    }

    // The other site's own export has a row of every kind.
    let (_, own) = install.export(Some("harbour")).await;
    for name in &theirs {
        assert!(own.contains_key(name), "{name} is not in the site's export");
    }
    // Beside them only what a new site is given: its copy of the main site's type,
    // with the lens and the search weight of it.
    let given: Vec<String> = marked(&own, "main")
        .iter()
        .map(|file| match file.strip_prefix("search_field_config.") {
            Some(_) => "search_field_config".to_string(),
            None => file.clone(),
        })
        .collect();
    assert_eq!(
        given,
        [
            "item_type.w2_main.yml",
            "lens.w2_main.card.yml",
            "search_field_config"
        ]
    );

    // What the other site then makes of that weight and that lens stays its own: the
    // main site's export is as before, and that set, loaded again without a site,
    // changes nothing there.
    let edited: BTreeMap<String, Vec<u8>> = own
        .iter()
        .filter(|(file, _)| marked(&own, "main").contains(file) && !file.starts_with("item_type"))
        .map(|(file, bytes)| {
            let text = String::from_utf8_lossy(bytes)
                .replace("weight: A", "weight: D")
                .replace("field: field_note", "field: field_topic");
            assert_ne!(text.as_bytes(), &bytes[..], "{file} is edited");
            (file.clone(), text.into_bytes())
        })
        .collect();
    install
        .import(write_files(&edited).path(), Some("harbour"))
        .await
        .unwrap_or_else(|e| panic!("the site's edit: {e:#}"));
    let site_has = install.export(Some("harbour")).await.1;
    let (_, main_has) = install.export(None).await;
    for (file, bytes) in &before {
        assert!(main_has[file] == *bytes, "the edit reached {file}");
    }
    install
        .import(write_files(&main_has).path(), None)
        .await
        .unwrap_or_else(|e| panic!("the main site's set again: {e:#}"));
    let settings = |files: &BTreeMap<String, Vec<u8>>| -> BTreeMap<String, String> {
        files
            .iter()
            .filter(|(f, _)| f.starts_with("lens.") || f.starts_with("search_field_config."))
            .map(|(f, bytes)| (f.clone(), String::from_utf8_lossy(bytes).into_owned()))
            .collect()
    };
    assert!(
        settings(&site_has)
            .values()
            .any(|f| f.contains("weight: D"))
    );
    assert_eq!(
        settings(&install.export(Some("harbour")).await.1),
        settings(&site_has),
        "an import without a site changed another site's weight or lens"
    );

    // A fresh install with the plugin enabled, whose permissions a role of the set
    // holds, takes the set and gives it back.
    let fresh = Install::new("w2_fresh").await;
    let status = format!("plugin_status.{PLUGIN}.yml");
    let plugin = write_files(&BTreeMap::from([(status.clone(), after[&status].clone())]));
    fresh
        .import(plugin.path(), None)
        .await
        .expect("enable the plugin");
    let set = write_files(&after);
    fresh
        .import(set.path(), None)
        .await
        .unwrap_or_else(|e| panic!("an empty install refuses the set: {e:#}"));
    let (_, again) = fresh.export(None).await;
    for name in &names {
        assert!(again.contains_key(name), "{name} did not arrive");
    }
}

/// An install of one site: every row, the same bytes each time, nothing said.
#[tokio::test(flavor = "multi_thread")]
async fn a_single_site_exports_everything_and_says_nothing_of_others() {
    let (install, names) = main_with_content("w2_one").await;
    // A gather and a redirect the network made for every site are the main site's
    // to export.
    for sql in [
        "UPDATE gather_query SET tenant_id = NULL WHERE query_id = 'w2_main'",
        "UPDATE redirect SET tenant_id = NULL WHERE source = '/old-w2_main'",
    ] {
        let done = sqlx::query(sql).execute(install.pool()).await;
        if let Err(e) = done {
            assert!(e.to_string().contains("null value"), "{sql}: {e}");
        }
    }
    let (said, first) = install.export(None).await;
    for name in &names {
        assert!(first.contains_key(name), "{name} is not exported");
    }
    assert!(said.warnings.is_empty(), "{:?}", said.warnings);
    // Every item that stands on its own is there, whatever made it.
    let items: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM item WHERE kind NOT IN (1, 2, 4, 7, 8) \
         AND NOT EXISTS (SELECT 1 FROM tile_placement p WHERE p.id = item.id)",
    )
    .fetch_all(install.pool())
    .await
    .unwrap();
    assert!(!items.is_empty());
    for id in items {
        assert!(first.contains_key(&format!("item.{id}.yml")), "item {id}");
    }
    let (_, second) = install.export(None).await;
    assert!(first == second, "two exports differ");
}
