#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every write of a translation goes through one function (BG167b,
//! `docs/design/translations-as-items.md`), so a config import is refused what
//! the translate screen is refused, and tells the plugins what it changed, as
//! the screen does. `translation_guard_test.rs` holds that no code writes the
//! table beside it.
//!
//! Each test has a database of its own, a copy of a migrated template: it
//! enables a plugin and writes a whole config set.
//!
//! Requires Postgres (a user allowed to create a database), Redis and the
//! `test_item_writer` fixture `.wasm` (`./scripts/ci-build-plugins.sh`), which
//! records every item tap in `tiw_log`.

mod common;

use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config::Config;
use trovato_kernel::config_storage::yaml::{import_changed_config, import_config};
use trovato_kernel::config_storage::{
    ConfigEntity, ConfigStorage, DirectConfigStorage, PluginConfigSet,
};
use trovato_kernel::content::TranslationSave;
use trovato_kernel::content::moderation::Request;
use trovato_kernel::models::Item;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::state::AppState;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const WITNESS: &str = "test_item_writer";

/// A migrated database of the test's own with the translation table, Italian
/// and French, and the witness plugin enabled.
struct Site {
    db: Option<trovato_test_utils::ScratchDb>,
    plugins: tempfile::TempDir,
}

impl Drop for Site {
    fn drop(&mut self) {
        if let Some(db) = self.db.take() {
            db.drop_at_exit();
        }
    }
}

impl Site {
    async fn new(label: &str) -> Self {
        let db = common::migrated_db::migrated_scratch_file_copy(label).await;
        let root = common::project_root().join("plugins");
        let mut migrations: Vec<_> =
            std::fs::read_dir(root.join("trovato_content_translation/migrations"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
        migrations.sort();
        for path in migrations {
            sqlx::raw_sql(sqlx::AssertSqlSafe(std::fs::read_to_string(path).unwrap()))
                .execute(db.pool())
                .await
                .unwrap();
        }
        sqlx::raw_sql(
            "INSERT INTO language (id, label, weight, is_default, direction) \
             VALUES ('it', 'Italian', 1, false, 'ltr'), ('fr', 'French', 2, false, 'ltr') \
             ON CONFLICT (id) DO NOTHING; \
             CREATE TABLE tiw_log (id BIGSERIAL PRIMARY KEY, tap TEXT NOT NULL, \
               item_id TEXT NOT NULL, title TEXT NOT NULL, note TEXT NOT NULL)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        trovato_kernel::plugin::status::install_plugin(db.pool(), WITNESS, "1.0.0")
            .await
            .unwrap();
        let plugins = tempfile::tempdir().unwrap();
        let target = plugins.path().join(WITNESS);
        std::fs::create_dir_all(&target).unwrap();
        for extension in ["info.toml", "wasm"] {
            let file = format!("{WITNESS}.{extension}");
            std::fs::copy(root.join(WITNESS).join(&file), target.join(&file)).unwrap_or_else(|e| {
                panic!("copy {file}: {e} (build the fixture: ./scripts/ci-build-plugins.sh)")
            });
        }
        Self {
            db: Some(db),
            plugins,
        }
    }

    fn pool(&self) -> &PgPool {
        self.db.as_ref().expect("held until drop").pool()
    }

    fn config(&self) -> Config {
        trovato_kernel::tls::install_crypto_provider();
        let mut config = Config::from_env().expect("load the config");
        config.database_url = self.db.as_ref().expect("held until drop").url();
        config.database_max_connections = 4;
        config.plugins_dirs = vec![self.plugins.path().to_path_buf()];
        config.templates_dirs = vec![common::project_root().join("templates")];
        config.runtime.static_dirs = vec![common::project_root().join("static")];
        config
    }

    /// The storage `trovato config import` uses.
    async fn storage(&self) -> DirectConfigStorage {
        let config = self.config();
        DirectConfigStorage::new(self.pool().clone())
            .with_plugins(PluginConfigSet::discover(&config.plugins_dirs).await)
            .with_lifecycle(config)
    }

    /// Import `files`, `(name, text)`; the error's text when it is refused.
    async fn import(&self, files: &[(String, String)]) -> Result<(), String> {
        self.import_as(files, false).await
    }

    async fn import_as(&self, files: &[(String, String)], dry_run: bool) -> Result<(), String> {
        let dir = set(files);
        import_config(&self.storage().await, self.pool(), dir.path(), dry_run)
            .await
            .map(|_| ())
            .map_err(|e| format!("{e:#}"))
    }

    /// Every translation of `item`: language, title and fields.
    async fn words(&self, item: Uuid) -> Vec<(String, String, Value)> {
        sqlx::query_as(
            "SELECT language, title, fields FROM item_translation \
             WHERE item_id = $1 ORDER BY language",
        )
        .bind(item)
        .fetch_all(self.pool())
        .await
        .unwrap()
    }

    /// The `tap_item_update` calls about `item`, by the title each was given.
    async fn updates(&self, item: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT title FROM tiw_log WHERE tap = 'update' AND item_id = $1 ORDER BY id",
        )
        .bind(item.to_string())
        .fetch_all(self.pool())
        .await
        .unwrap()
    }

    async fn stored(&self, item: Uuid) -> bool {
        Item::find_by_id(self.pool(), item).await.unwrap().is_some()
    }

    /// A translation as older code could leave it, past every check.
    async fn put_row(&self, item: Uuid, language: &str, title: &str) {
        common::translate(
            self.pool(),
            item,
            language,
            title,
            serde_json::json!({"body": "vecchio"}),
        )
        .await;
    }
}

fn set(files: &[(String, String)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    dir
}

fn page(id: Uuid, title: &str, language: &str) -> (String, String) {
    (
        format!("item.{id}.yml"),
        format!(
            "id: {id}\ntype: page\ntitle: {title}\nstatus: 1\nlanguage: {language}\n\
             fields:\n  body: the original\n"
        ),
    )
}

fn translation(item: Uuid, language: &str, title: &str, body: &str) -> (String, String) {
    (
        format!("item_translation.{item}.{language}.yml"),
        format!(
            "item_id: {item}\nlanguage: {language}\ntitle: '{title}'\nfields:\n  body: '{body}'\n"
        ),
    )
}

/// A config file cannot turn a type of the kernel's own into another kind: the
/// import is refused before it writes anything, `--dry-run` says so, and the
/// storage refuses it by itself too. A network that held the name `comment`
/// for a content type before comments were items still imports its own export.
#[tokio::test]
async fn a_config_import_does_not_change_the_kind_of_the_kernels_own_types() {
    let site = Site::new("door_types").await;
    let kind = async |name: &str| -> String {
        // As the main site has it: a wrong write would make a copy of its own.
        sqlx::query_scalar("SELECT kind FROM item_type_of(NULL, $1)")
            .bind(name)
            .fetch_one(site.pool())
            .await
            .unwrap()
    };
    let file = |name: &str, kind: &str| {
        (
            format!("item_type.{name}.yml"),
            format!(
                "type: {name}\nlabel: Mine\ndescription: null\nhas_title: true\n\
                 title_label: null\nplugin: core\nsettings: {{}}\n{kind}"
            ),
        )
    };
    let bystander = file("door_bystander", "");
    for name in ["comment", "menu_link", "translation"] {
        for (said, what) in [("", "content"), ("kind: form\n", "form")] {
            for dry_run in [true, false] {
                let refused = site
                    .import_as(&[file(name, said), bystander.clone()], dry_run)
                    .await
                    .expect_err("refused");
                for part in [&format!("item_type.{name}.yml"), "the kernel's own", what] {
                    assert!(refused.contains(part), "{name}, {what}: {refused}");
                }
                assert_eq!(kind(name).await, name);
            }
        }
        let direct: trovato_kernel::models::ItemType = serde_json::from_value(serde_json::json!({
            "type": name, "label": "Mine", "description": null, "has_title": true,
            "title_label": null, "plugin": "core", "settings": {}
        }))
        .unwrap();
        let refused = site
            .storage()
            .await
            .save(&ConfigEntity::ItemType(direct))
            .await
            .expect_err("refused");
        assert!(
            refused.to_string().contains("the kernel's own"),
            "{refused}"
        );
        assert_eq!(kind(name).await, name);
    }
    let written: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item_type_of(NULL, 'door_bystander'))")
            .fetch_one(site.pool())
            .await
            .unwrap();
    assert!(!written, "a refused set writes nothing");

    // The old network's own type of the name.
    sqlx::query("UPDATE item_type SET kind = 'content' WHERE type = 'comment'")
        .execute(site.pool())
        .await
        .unwrap();
    site.import(&[file("comment", "")]).await.unwrap();
    assert_eq!(kind("comment").await, "content");
}

/// A translation into the language the item is written in is refused, before
/// anything of the set is written, and `--dry-run` says so. The item's language
/// is the one the set gives it, or else the stored one.
#[tokio::test]
async fn an_import_is_refused_a_translation_into_the_items_own_language() {
    let site = Site::new("door_own").await;
    let (item, other) = (Uuid::now_v7(), Uuid::now_v7());
    let files = [
        page(item, "Farmhouse", "en"),
        page(other, "Other", "en"),
        translation(item, "en", "Farmhouse again", "twice"),
    ];
    for dry_run in [true, false] {
        let refused = site.import_as(&files, dry_run).await.expect_err("refused");
        assert!(refused.contains("own language"), "{refused}");
        assert!(
            refused.contains(&format!("item_translation.{item}.en.yml")),
            "{refused}"
        );
        assert!(!site.stored(other).await, "nothing of the set is written");
    }

    // Stored in English, and Italian once the set is imported.
    site.import(&files[..1]).await.unwrap();
    let italian = [
        page(item, "Casale", "it"),
        translation(item, "it", "Casale", "due"),
    ];
    let refused = site.import(&italian).await.expect_err("refused");
    assert!(refused.contains("own language"), "{refused}");
    let refused = site.import(&files[2..]).await.expect_err("refused");
    assert!(refused.contains("own language"), "{refused}");
    assert!(site.words(item).await.is_empty());
    assert!(
        site.updates(item).await.is_empty(),
        "and no plugin hears of it"
    );
}

/// A comment is in the words of whoever wrote it: no import translates one.
#[tokio::test]
async fn an_import_is_refused_a_translation_of_a_comment() {
    let site = Site::new("door_comment").await;
    let (item, comment) = (Uuid::now_v7(), Uuid::now_v7());
    site.import(&[page(item, "Farmhouse", "en")]).await.unwrap();
    let author = trovato_kernel::services::system_account::account_id(
        site.pool(),
        trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
    )
    .await
    .unwrap();
    let mut tx = site.pool().begin().await.unwrap();
    trovato_kernel::content::comment_kind::place_import(
        &mut tx,
        &trovato_kernel::content::comment_kind::ImportedComment {
            id: comment,
            host_id: item,
            item_type: "comment",
            parent_id: None,
            author_id: author,
            title: "Said",
            fields: &json!({ "body": { "value": "said", "format": "plain_text" } }),
            status: 1,
            created: 1000,
            changed: 1000,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let files = [translation(comment, "it", "Detto", "detto")];
    for dry_run in [true, false] {
        let refused = site.import_as(&files, dry_run).await.expect_err("refused");
        assert!(refused.contains("a comment is not translated"), "{refused}");
    }
    assert!(site.words(comment).await.is_empty());

    // A write of the storage itself, which no check of the set came before.
    let entity = trovato_kernel::config_storage::ConfigEntity::ItemTranslation(
        trovato_kernel::config_storage::ConfigItemTranslation {
            item_id: comment,
            language: "it".to_string(),
            title: "Detto".to_string(),
            fields: json!({}),
            status: 1,
        },
    );
    assert!(site.storage().await.save(&entity).await.is_err());
    assert!(site.words(comment).await.is_empty());
}

/// The screen asks for a title, and stores fields by their name.
#[tokio::test]
async fn an_import_is_refused_a_translation_without_a_title() {
    let site = Site::new("door_title").await;
    let item = Uuid::now_v7();
    site.import(&[page(item, "Farmhouse", "en")]).await.unwrap();
    let refused = site
        .import(&[translation(item, "it", " ", "corpo")])
        .await
        .expect_err("refused");
    assert!(refused.contains("needs a title"), "{refused}");
    let list = (
        format!("item_translation.{item}.it.yml"),
        format!("item_id: {item}\nlanguage: it\ntitle: Casale\nfields: [corpo]\n"),
    );
    let refused = site.import(&[list]).await.expect_err("refused");
    assert!(refused.contains("fields by name"), "{refused}");
    assert!(site.words(item).await.is_empty());

    // A file with a title alone is a valid start.
    let title_only = (
        format!("item_translation.{item}.it.yml"),
        format!("item_id: {item}\nlanguage: it\ntitle: Casale\n"),
    );
    site.import(&[title_only]).await.unwrap();
    assert_eq!(
        site.words(item).await,
        [("it".to_string(), "Casale".to_string(), json!({}))]
    );
}

/// A config file that would make a field the same in every language, while a
/// translation holds a value of its own there, is refused before anything is
/// written, and says which: `trovato config import` cannot ask.
#[tokio::test]
async fn an_import_does_not_hide_translated_values() {
    let site = Site::new("door_shared").await;
    let item = Uuid::now_v7();
    let file = |settings: &str| {
        let text = format!(
            "type: page\nlabel: Page\ndescription: null\nhas_title: true\ntitle_label: null\n\
             plugin: core\nsettings:\n  fields:\n  - field_name: body\n    label: Body\n    \
             field_type:\n      Text:\n        max_length: null\n{settings}"
        );
        ("item_type.page.yml".to_string(), text)
    };
    let shared = file("    settings:\n      translatable: false\n");
    site.import(&[page(item, "Farmhouse", "en"), file("")])
        .await
        .unwrap();
    site.import(&[translation(item, "it", "Casale", "corpo")])
        .await
        .unwrap();
    let before = site.words(item).await;
    for dry_run in [true, false] {
        let refused = site
            .import_as(std::slice::from_ref(&shared), dry_run)
            .await
            .expect_err("refused");
        assert!(
            refused.contains("1 translation(s) hold a value"),
            "{refused}"
        );
        assert!(refused.contains(&item.to_string()), "{refused}");
    }
    let kept: Value = sqlx::query_scalar("SELECT settings FROM item_type_of(NULL, 'page')")
        .fetch_one(site.pool())
        .await
        .unwrap();
    assert!(!kept.to_string().contains("translatable"), "{kept}");
    assert_eq!(site.words(item).await, before);

    // With no such value there is nothing to hide.
    site.import(&[translation(item, "it", "Casale", "the original")])
        .await
        .unwrap();
    site.import(&[shared]).await.expect("nothing is hidden");
}

/// A tile's settings are the same in every language unless its owner says that
/// each has its own, which is stored as `translatable: null`. An import of the
/// type without that key would share the setting again, so it is refused while
/// a translation holds one of its own, as for any other field.
#[tokio::test]
async fn an_import_does_not_hide_a_translated_tile_setting() {
    let site = Site::new("door_tile").await;
    let stored: Value = sqlx::query_scalar("SELECT settings FROM item_type WHERE type = 'menu'")
        .fetch_one(site.pool())
        .await
        .unwrap();
    // JSON is YAML too.
    let file = |own: bool| {
        let mut settings = stored.clone();
        for field in settings["fields"].as_array_mut().unwrap() {
            if own && field["field_name"] == "menu" {
                field["settings"]["translatable"] = Value::Null;
            }
        }
        let text = format!(
            "type: menu\nkind: tile\nlabel: Menu\ndescription: null\nhas_title: true\n\
             title_label: Title\nplugin: core\nsettings: {settings}\n"
        );
        ("item_type.menu.yml".to_string(), text)
    };
    site.import(&[file(true)]).await.unwrap();
    let tile = Uuid::now_v7();
    let main = format!(
        "id: {tile}\ntype: menu\ntitle: Pages\nstatus: 1\nlanguage: en\nfields:\n  menu: main\n"
    );
    site.import(&[(format!("item.{tile}.yml"), main)])
        .await
        .unwrap();
    common::translate(
        site.pool(),
        tile,
        "it",
        "Pagine",
        json!({ "menu": "pagine" }),
    )
    .await;
    let before = site.words(tile).await;
    for dry_run in [true, false] {
        let refused = site
            .import_as(&[file(false)], dry_run)
            .await
            .expect_err("refused");
        assert!(
            refused.contains("field 'menu': 1 translation(s) hold a value"),
            "{refused}"
        );
        assert!(refused.contains(&tile.to_string()), "{refused}");
    }
    assert_eq!(site.words(tile).await, before);
    site.import(&[file(true)]).await.expect("nothing is hidden");

    // With no value of its own there is nothing to hide.
    common::translate(site.pool(), tile, "it", "Pagine", json!({})).await;
    site.import(&[file(false)])
        .await
        .expect("nothing is hidden");
}

/// An import that leaves a link one address in every language, where it had one
/// in each, hides no title: one beside the item's own address is not stopped
/// and goes on showing, and one beside its own address stops it. The site's
/// export then says what is stored, the address that is not shown and the
/// newest title each for itself, and goes back in as it is.
#[tokio::test]
async fn an_import_keeps_a_links_translated_title() {
    use trovato_kernel::content::translation;

    let site = Site::new("door_link").await;
    let (same, own) = (Uuid::now_v7(), Uuid::now_v7());
    let file = |settings: &str| {
        let text = format!(
            "type: page\nlabel: Page\ndescription: null\nhas_title: true\ntitle_label: null\n\
             plugin: core\nsettings:\n  fields:\n  - field_name: map\n    label: Map\n    \
             field_type: Link\n{settings}"
        );
        ("item_type.page.yml".to_string(), text)
    };
    let each = file("    settings:\n      translatable: true\n");
    site.import(&[page(same, "Farmhouse", "en"), page(own, "Barn", "en"), each])
        .await
        .unwrap();
    for item in [same, own] {
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(item)
            .bind(json!({"map": {"uri": "/map", "title": "Map"}}))
            .execute(site.pool())
            .await
            .unwrap();
    }
    let put = async |item: Uuid, map: Value| {
        common::translate(site.pool(), item, "it", "Casale", json!({ "map": map })).await;
    };
    put(same, json!({"uri": "/map", "title": "Mappa"})).await;
    put(own, json!({"uri": "/mappa", "title": "Pianta"})).await;
    let refused = site.import(&[file("")]).await.expect_err("refused");
    assert!(
        refused.contains("1 translation(s) hold a value"),
        "{refused}"
    );
    assert!(refused.contains(&own.to_string()), "{refused}");
    // Without the one that has its own address, nothing is hidden.
    common::remove_translations(site.pool(), own).await;
    site.import(&[file("")]).await.expect("nothing is hidden");
    put(own, json!({"uri": "/mappa", "title": "Pianta"})).await;

    let definitions = serde_json::from_value::<Vec<trovato_sdk::types::FieldDefinition>>(
        json!([{"field_name": "map", "label": "Map", "field_type": "Link"}]),
    )
    .unwrap();
    let shown = async |item: Uuid| -> Value {
        let mut fields = json!({"map": {"uri": "/map", "title": "Map"}});
        let words = site.words(item).await.remove(0).2;
        translation::overlay_words(&mut fields, &words, &definitions);
        fields["map"].clone()
    };
    assert_eq!(shown(same).await, json!({"uri": "/map", "title": "Mappa"}));
    assert_eq!(shown(own).await, json!({"uri": "/map", "title": "Pianta"}));

    // A newer title is stored beside the link that is held whole.
    sqlx::query(
        "UPDATE item SET fields = fields || '{\"_words\": {\"map\": {\"title\": \"Carta\"}}}' \
         WHERE kind = 8 AND host_id = $1",
    )
    .bind(own)
    .execute(site.pool())
    .await
    .unwrap();
    let before = site.words(own).await;
    let dir = tempfile::tempdir().unwrap();
    let storage = site.storage().await;
    trovato_kernel::config_storage::yaml::export_config(&storage, site.pool(), dir.path(), false)
        .await
        .unwrap();
    let name = format!("item_translation.{own}.it.yml");
    let text = std::fs::read_to_string(dir.path().join(&name)).unwrap();
    for part in ["/mappa", "Pianta", "Carta"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    site.import(&[(name.clone(), text.clone())]).await.unwrap();
    assert_eq!(site.words(own).await, before, "nothing is written");
    let changed = text.replace("title: Casale", "title: Podere");
    assert_ne!(changed, text);
    site.import(&[(name, changed)]).await.unwrap();
    let after = site.words(own).await;
    assert_eq!(after[0].1, "Podere");
    assert_eq!(after[0].2, before[0].2, "the words are as they were");
}

/// Older code left rows the screen refuses today: one without a title. (One
/// into the language of its item stopped the move into items.) Such a site's
/// own export goes back in: a
/// file that is what is stored writes nothing, so nothing is refused, and no
/// plugin is told. A file that says something else is refused as ever.
#[tokio::test]
async fn an_import_of_a_sites_own_export_leaves_an_old_translation_alone() {
    let site = Site::new("door_old").await;
    let (item, untitled) = (Uuid::now_v7(), Uuid::now_v7());
    site.import(&[page(item, "Farmhouse", "en"), page(untitled, "Barn", "en")])
        .await
        .unwrap();
    site.put_row(item, "it", "Casale").await;
    site.put_row(untitled, "it", "").await;
    // No item becomes one in a language it is translated into.
    let refused = site
        .import(&[page(item, "Casale", "it")])
        .await
        .expect_err("refused");
    assert!(refused.contains("has a translation into it"), "{refused}");
    let rows = async || -> Vec<String> {
        sqlx::query_scalar("SELECT to_jsonb(t)::text FROM item_translation t ORDER BY item_id")
            .fetch_all(site.pool())
            .await
            .unwrap()
    };
    let (before, told) = (rows().await, site.updates(item).await.len());
    assert_eq!(before.len(), 2);

    let dir = tempfile::tempdir().unwrap();
    let storage = site.storage().await;
    trovato_kernel::config_storage::yaml::export_config(&storage, site.pool(), dir.path(), false)
        .await
        .unwrap();
    assert!(
        dir.path()
            .join(format!("item_translation.{item}.it.yml"))
            .exists()
    );
    for dry_run in [true, false] {
        import_config(&storage, site.pool(), dir.path(), dry_run)
            .await
            .unwrap();
    }
    import_changed_config(&storage, site.pool(), dir.path(), false)
        .await
        .unwrap();
    assert_eq!(rows().await, before, "not one column moved");
    assert_eq!(site.updates(item).await.len(), told);
    assert!(site.updates(untitled).await.is_empty());

    let refused = site
        .import(&[translation(item, "en", "Casale", "altro")])
        .await
        .expect_err("refused");
    assert!(refused.contains("own language"), "{refused}");
    let refused = site
        .import(&[translation(untitled, "it", "", "altro")])
        .await
        .expect_err("refused");
    assert!(refused.contains("needs a title"), "{refused}");
    assert_eq!(rows().await, before);
}

/// `tap_item_update` fires with the original once for each translation the
/// import wrote anew or changed, after it is stored, and not for one it left
/// as it was.
#[tokio::test]
async fn an_import_tells_the_plugins_which_translations_it_changed() {
    let site = Site::new("door_tap").await;
    let item = Uuid::now_v7();
    let italian = translation(item, "it", "Casale", "corpo");
    let french = translation(item, "fr", "Ferme", "corps");
    let first = [
        page(item, "Farmhouse", "en"),
        italian.clone(),
        french.clone(),
    ];
    site.import(&first).await.unwrap();
    assert_eq!(site.updates(item).await, ["Farmhouse", "Farmhouse"]);

    // The same set again changes nothing.
    site.import(&first).await.unwrap();
    assert_eq!(site.updates(item).await.len(), 2, "nothing changed");

    // One language changed.
    let changed = translation(item, "fr", "Ferme", "corps neuf");
    site.import(&[italian.clone(), changed.clone()])
        .await
        .unwrap();
    assert_eq!(site.updates(item).await.len(), 3, "the French alone");
    assert_eq!(
        site.words(item).await[0],
        (
            "fr".to_string(),
            "Ferme".to_string(),
            json!({ "body": "corps neuf" })
        )
    );

    // `--dry-run` and an import that leaves out what is unchanged.
    site.import_as(&[italian.clone(), french], true)
        .await
        .unwrap();
    let dir = set(&[italian, changed]);
    import_changed_config(&site.storage().await, site.pool(), dir.path(), false)
        .await
        .unwrap();
    assert_eq!(site.updates(item).await.len(), 3);
}

/// When the plugins cannot be loaded, no translation is written that they
/// would not hear of.
#[tokio::test]
async fn an_import_that_cannot_load_the_taps_writes_no_translation() {
    let site = Site::new("door_unloaded").await;
    let item = Uuid::now_v7();
    site.import(&[page(item, "Farmhouse", "en")]).await.unwrap();
    let mut broken = site.config();
    broken.redis_url = "not a redis address".to_string();
    let storage = DirectConfigStorage::new(site.pool().clone())
        .with_plugins(PluginConfigSet::discover(&broken.plugins_dirs).await)
        .with_lifecycle(broken);
    let dir = set(&[translation(item, "it", "Casale", "corpo")]);
    let refused = import_config(&storage, site.pool(), dir.path(), false)
        .await
        .expect_err("refused");
    assert!(
        format!("{refused:#}").contains("not written"),
        "{refused:#}"
    );
    assert!(site.words(item).await.is_empty());
}

/// Taking a translation away through the config storage is told too.
#[tokio::test]
async fn a_translation_the_config_storage_deletes_is_told() {
    let site = Site::new("door_delete").await;
    let item = Uuid::now_v7();
    site.import(&[
        page(item, "Farmhouse", "en"),
        translation(item, "it", "Casale", "corpo"),
    ])
    .await
    .unwrap();
    let storage = site.storage().await;
    let id = format!("{item}.it");
    assert!(storage.delete("item_translation", &id).await.unwrap());
    assert!(site.words(item).await.is_empty());
    assert_eq!(site.updates(item).await.len(), 2);
    assert!(!storage.delete("item_translation", &id).await.unwrap());
    assert_eq!(site.updates(item).await.len(), 2, "nothing was there");
}

/// A copy of an item copies the words it has, also those no screen would take
/// today: a translation into the item's own language, or without a title,
/// that an import of an older release stored. No words are lost to a rule that
/// came later.
#[tokio::test]
async fn a_clone_copies_translations_as_they_are() {
    let site = Site::new("door_clone").await;
    let item = Uuid::now_v7();
    site.import(&[page(item, "Farmhouse", "en")]).await.unwrap();
    site.put_row(item, "fr", "Farmhouse again").await;
    site.put_row(item, "it", "").await;
    let state = AppState::new(&site.config()).await.unwrap();
    let author = Item::find_by_id(site.pool(), item)
        .await
        .unwrap()
        .unwrap()
        .author_id;
    let admin = UserContext::administrator(author, vec![]);
    let copy = state
        .items()
        .clone_item(item, &admin, true)
        .await
        .expect("cloned");
    assert_eq!(copy.stage_id, LIVE_STAGE_ID);
    let words = site.words(copy.id).await;
    assert_eq!(words.len(), 2, "{words:?}");
    assert_eq!(words[0].1, "Copy of Farmhouse again");
    assert_eq!(words[1].2, json!({ "body": "vecchio" }));
    assert_eq!(site.updates(copy.id).await.len(), 1, "told once");
}

/// A save that says whether its words started from a machine draft.
fn marked<'a>(title: &'a str, fields: &'a Value, machine: bool) -> TranslationSave<'a> {
    TranslationSave {
        title,
        fields,
        asked: Request::Unnamed,
        machine_draft: Some(machine),
        source: None,
        seen: trovato_kernel::content::translation_drafts::Seen::Unsaid,
    }
}

/// The mark of a machine draft is written with the words, and a write that
/// says nothing of it leaves it.
#[tokio::test]
async fn a_machine_draft_is_marked_with_its_words() {
    let site = Site::new("door_machine").await;
    let item = Uuid::now_v7();
    site.import(&[
        page(item, "Farmhouse", "en"),
        translation(item, "it", "Casale", "corpo"),
    ])
    .await
    .unwrap();
    let state = AppState::new(&site.config()).await.unwrap();
    let items = state.items();
    let admin = UserContext::administrator(Uuid::nil(), vec![]);
    assert!(!items.is_machine_draft(item, "it").await);
    let none = json!({});
    items
        .translate_with(item, "it", marked("Casale", &none, true), &admin)
        .await
        .unwrap();
    assert!(items.is_machine_draft(item, "it").await);
    items
        .translate(item, "it", "Il casale", &json!({}), &admin)
        .await
        .unwrap();
    assert!(
        items.is_machine_draft(item, "it").await,
        "said nothing of it"
    );
    items
        .translate_with(item, "it", marked("Il casale", &none, false), &admin)
        .await
        .unwrap();
    assert!(!items.is_machine_draft(item, "it").await);
}

/// `trovato import` writes a language without a plugin hearing of it, as it
/// writes an item, and on a site whose default stage is not Live only onto an
/// item of that stage: words in a stage are not imported.
#[tokio::test]
async fn an_imported_language_tells_no_plugin_and_goes_on_no_stage() {
    let site = Site::new("door_records").await;
    let state = AppState::new(&site.config()).await.unwrap();
    let [live, staged, stage] = std::array::from_fn(|_| Uuid::now_v7());
    let item = |id: Uuid| {
        json!({"type": "item", "id": id, "item_type": "page", "title": "Farmhouse",
               "author_id": Uuid::nil(), "created": 1_500_000_000, "changed": 1_500_000_000,
               "language": "en"})
    };
    let words = |of: Uuid| {
        json!({"type": "translation", "id": Uuid::now_v7(), "item_id": of, "language": "it",
               "title": "Casale", "author_id": Uuid::nil(), "created": 1_500_000_000,
               "changed": 1_500_000_000})
    };
    let import = async |lines: &[Value]| {
        let file: String = lines.iter().map(|l| format!("{l}\n")).collect();
        trovato_kernel::import::import(&state, file.as_bytes(), false).await
    };
    let before = words(live);
    let report = import(&[item(live), before.clone()])
        .await
        .expect("imports");
    assert_eq!(report.changes(), 2);
    assert_eq!(site.words(live).await.len(), 1);
    let told: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tiw_log")
        .fetch_one(site.pool())
        .await
        .unwrap();
    assert_eq!(told, 0);

    for sql in [
        "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
         VALUES ($1, 'stages', 'Incoming', 0, 0, 0)",
        "UPDATE stage_config SET is_default = FALSE WHERE $1 IS NOT NULL",
        "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
         VALUES ($1, 'incoming', 'internal', TRUE)",
    ] {
        sqlx::query(sql)
            .bind(stage)
            .execute(site.pool())
            .await
            .unwrap();
    }
    // What is there already is asked nothing.
    let again = import(&[before]).await.expect("the same words");
    assert_eq!(again.changes(), 0);
    let mut french = words(live);
    french["language"] = json!("fr");
    let refused = import(&[french]).await.expect_err("on no stage");
    assert!(format!("{refused:#}").contains("stage"), "{refused:#}");
    import(&[item(staged), words(staged)])
        .await
        .expect("beside its item");
    let on: Vec<Uuid> = sqlx::query_scalar("SELECT stage_id FROM item WHERE host_id = $1")
        .bind(staged)
        .fetch_all(site.pool())
        .await
        .unwrap();
    assert_eq!(on, [stage]);
}
