// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Item taps by kind (BG11 part 5b): a plugin hears of content items, and of
//! an item of another kind only when its manifest's `item_tap_kinds` names it.
//!
//! `test_item_taps` records every item tap it receives with the whole payload.
//! As shipped it names no kind; a copy whose manifest does is the plugin that
//! asked. Each is loaded into an item service of the test's own, so nothing
//! else in the database reaches it.

mod common;
#[path = "common/profiles.rs"]
mod profiles;

use std::path::Path;
use std::sync::Arc;

use common::{TestApp, defer_cleanup, run_test, shared_app};
use profiles::{forget_heard, heard_naming};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::content::ItemService;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateItemType, Item, ItemType, UpdateItem};
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::tap::{RequestServices, TapDispatcher, TapRegistry, UserContext};
use uuid::Uuid;

const PLUGIN: &str = "test_item_taps";

/// Every write tap and the view tap, as one item's life fires them: create,
/// update, translate, view, delete.
const LIFE: [&str; 9] = [
    "presave",
    "insert",
    "update_index",
    "presave",
    "update",
    "update_index",
    "update",
    "view",
    "delete",
];

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// The fixture's log table, which it writes with `execute-raw`; created by the
/// suite, so no plugin migration has to run.
async fn ensure_log(pool: &PgPool) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(0x0B11_05B0_0001_i64)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS tit_log (id BIGSERIAL PRIMARY KEY, tap TEXT NOT NULL, \
         item_type TEXT NOT NULL, payload TEXT NOT NULL)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

/// Take what the fixture recorded of items of `item_type`: `(tap, payload)`,
/// in the order the taps fired. For a type of the test's own: every profile is of
/// one type, so those are asked for by [`heard_naming`].
async fn heard(pool: &PgPool, item_type: &str) -> Vec<(String, Value)> {
    heard_as_sent(pool, item_type)
        .await
        .into_iter()
        .map(|(tap, payload)| (tap, serde_json::from_str(&payload).unwrap()))
        .collect()
}

/// [`heard`], each payload the text the plugin was sent.
async fn heard_as_sent(pool: &PgPool, item_type: &str) -> Vec<(String, String)> {
    let rows: Vec<(i64, String, String)> =
        sqlx::query_as("DELETE FROM tit_log WHERE item_type = $1 RETURNING id, tap, payload")
            .bind(item_type)
            .fetch_all(pool)
            .await
            .unwrap();
    let mut rows = rows;
    rows.sort_by_key(|(id, _, _)| *id);
    rows.into_iter()
        .map(|(_, tap, payload)| (tap, payload))
        .collect()
}

/// A type of `kind`, removed with its items and what was recorded of them
/// when the test ends.
async fn type_of(app: &TestApp, kind: &str) -> String {
    let name = format!("k5bt_{kind}_{}", suffix());
    let settings = if kind == "media" {
        json!({
            "fields": [{ "field_name": "file", "field_type": "File", "label": "File" }],
            "media": { "source": "file", "source_field": "file" }
        })
    } else if kind == "tag" {
        // The fields the tag writer fills, as the seeded `tag` type has them.
        json!({
            "fields": [
                { "field_name": "description", "field_type": "TextLong", "label": "Description" },
                { "field_name": "weight", "field_type": "Integer", "label": "Weight" },
                { "field_name": "slug", "field_type": { "Text": { "max_length": 128 } }, "label": "Slug" },
                { "field_name": "parent", "field_type": { "RecordReference": "tag" },
                  "label": "Parents", "cardinality": -1, "settings": { "system": true } }
            ]
        })
    } else {
        json!({ "fields": [] })
    };
    let (pool, registry) = (app.db.clone(), Arc::clone(app.state.content_types()));
    let owned = name.clone();
    defer_cleanup(move || async move {
        registry.invalidate(&owned);
        for sql in [
            "UPDATE item SET current_revision_id = NULL WHERE type = $1",
            "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE type = $1)",
            "DELETE FROM item WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
            "DELETE FROM tit_log WHERE item_type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
        }
    });
    ItemType::create(
        &app.db,
        CreateItemType {
            type_name: name.clone(),
            label: name.clone(),
            description: None,
            has_title: Some(true),
            title_label: None,
            plugin: "core".to_string(),
            settings: Some(settings),
            kind: kind.to_string(),
        },
    )
    .await
    .expect("create a type of this kind");
    name
}

/// An item service whose one plugin is the fixture from `dir`.
fn service_from(app: &TestApp, dir: &Path) -> Arc<ItemService> {
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    runtime.load_plugin(&dir.join(PLUGIN)).unwrap_or_else(|e| {
        panic!("load {PLUGIN} (build it: ./scripts/ci-build-plugins.sh): {e:#}")
    });
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(runtime);
    let items = Arc::new(ItemService::new(
        app.db.clone(),
        dispatcher,
        services.clone(),
        std::time::Duration::from_secs(60),
        Default::default(),
    ));
    services.set_item_service(&items);
    items
}

/// The fixture as shipped: a plugin written for content.
fn content_plugin(app: &TestApp) -> Arc<ItemService> {
    service_from(app, &common::project_root().join("plugins"))
}

/// The directory of a copy of the fixture naming `kinds`, removed when the
/// test ends.
fn copy_naming(kinds: &[&str]) -> std::path::PathBuf {
    let dir = common::plugin_copy::copy_with_manifest(PLUGIN, |manifest| {
        format!("item_tap_kinds = {}\n{manifest}", json!(kinds))
    });
    let owned = dir.clone();
    defer_cleanup(move || async move {
        let _ = std::fs::remove_dir_all(owned);
    });
    dir
}

/// Create, update, translate, view and delete one item of `item_type`.
async fn live_a_life(items: &ItemService, item_type: &str) -> Item {
    let item = items
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: "Born".to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create the item");
    items
        .update(
            item.id,
            UpdateItem {
                title: Some("Grown".to_string()),
                status: None,
                promote: None,
                sticky: None,
                fields: None,
                log: None,
                stage_id: None,
                author_id: None,
                created: None,
            },
            &admin(),
        )
        .await
        .expect("update the item")
        .expect("the item");
    items
        .translate(item.id, "it", "Cresciuto", &json!({}), &admin())
        .await
        .expect("translate the item");
    items
        .load_for_view(item.id, &admin())
        .await
        .expect("view the item")
        .expect("the item");
    assert!(items.delete(item.id, &admin()).await.expect("delete it"));
    item
}

fn taps(heard: &[(String, Value)]) -> Vec<&str> {
    heard.iter().map(|(tap, _)| tap.as_str()).collect()
}

/// The keys every plugin's payload has had since before kinds, by tap: what a
/// plugin that names no kind still gets, and nothing else.
fn keys_of(item: &Item, tap: &str) -> Vec<String> {
    let mut keys: Vec<String> = match tap {
        "presave" => ["fields", "item_type", "status", "title"]
            .map(String::from)
            .to_vec(),
        _ => serde_json::to_value(item)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect(),
    };
    keys.sort();
    keys
}

/// The text a plugin was sent of an item tap before kinds, written out here
/// with the values of `sent` in it: the same keys in the same order, with the
/// same spacing. An item's keys are in the order the item has them, the others'
/// in alphabetical order.
fn before_kinds(tap: &str, sent: &Value) -> String {
    let keys: &[&str] = match tap {
        "presave" => &["fields", "item_type", "status", "title"],
        "access" => return serde_json::to_string(sent).unwrap(),
        _ => &[
            "id",
            "current_revision_id",
            "type",
            "title",
            "author_id",
            "status",
            "created",
            "changed",
            "promote",
            "sticky",
            "fields",
            "stage_id",
            "language",
            "item_group_id",
            "retention_days",
            "comment_mode",
        ],
    };
    let pairs: Vec<String> = keys
        .iter()
        .map(|key| format!("\"{key}\":{}", sent[key]))
        .collect();
    format!("{{{}}}", pairs.join(","))
}

/// A plugin that names no kind hears nothing of a media item, whatever is done
/// to it, and all of a content item, whose payload has no `kind`.
#[test]
fn a_plugin_that_names_no_kind_hears_of_content_alone() {
    run_test(async {
        let app = shared_app().await;
        ensure_log(&app.db).await;
        common::ensure_translation_table(app);
        let items = content_plugin(app);

        // A profile is made and deleted with its account; a save of it is an
        // account's change (`profile_items_test.rs`) and no item tap.
        let (account, profile) = person(app).await;
        // The presave tap is given no id, so the title says whose save it is.
        let title = format!("k5bt {}", Uuid::now_v7());
        let change = json!({ "title": title, "fields": { "notify_push": true } });
        let change = serde_json::from_value(change).unwrap();
        let marks = [account.to_string(), profile.to_string(), title];
        forget_heard(&app.db, &marks);
        items
            .update(profile, change, &admin())
            .await
            .expect("save the profile")
            .expect("it is there");
        let of_profiles = heard_naming(&app.db, &marks).await;
        assert_eq!(taps(&of_profiles), ["user_update"]);

        for kind in ["media", "tag", "form"] {
            let item_type = type_of(app, kind).await;
            if kind == "media" {
                live_a_life(&items, &item_type).await;
            } else if kind == "tag" {
                make_and_drop_tag(app, &items, &item_type).await;
            } else {
                // The other kinds take no translation.
                make_and_drop(&items, &item_type).await;
            }
            let of_kind = heard(&app.db, &item_type).await;
            assert!(of_kind.is_empty(), "{kind}: {:?}", taps(&of_kind));
        }

        let page = type_of(app, "content").await;
        let item = live_a_life(&items, &page).await;
        let as_sent = heard_as_sent(&app.db, &page).await;
        let of_content: Vec<(String, Value)> = as_sent
            .iter()
            .map(|(tap, text)| (tap.clone(), serde_json::from_str(text).unwrap()))
            .collect();
        for ((tap, text), (_, payload)) in as_sent.iter().zip(&of_content) {
            assert_eq!(*text, before_kinds(tap, payload), "{tap}: byte for byte");
        }
        let without_access: Vec<&str> = taps(&of_content)
            .into_iter()
            .filter(|t| *t != "access")
            .collect();
        assert_eq!(without_access, LIFE);
        for (tap, payload) in &of_content {
            let mut keys: Vec<String> = payload.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert!(!keys.contains(&"kind".to_string()), "{tap}: {payload}");
            if tap != "access" {
                assert_eq!(keys, keys_of(&item, tap), "{tap}: the payload is unchanged");
            }
        }
    });
}

/// An account of the test's own with its profile, removed when the test ends:
/// `(account, profile)`.
async fn person(app: &TestApp) -> (Uuid, Uuid) {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status) \
         VALUES ($1, 'k5bt_' || $1, '', $1 || '@example.invalid', 1)",
    )
    .bind(id)
    .execute(&app.db)
    .await
    .unwrap();
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    sqlx::query("SELECT create_profiles(ARRAY[$1])")
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
    let profile = sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    (id, profile)
}

/// Create and delete one tag of `item_type`, a type of kind tag, in a category
/// of the test's own whose tags are of that type: a tag item is made in its
/// category, never by a generic create.
async fn make_and_drop_tag(app: &TestApp, items: &ItemService, item_type: &str) {
    let category = format!("k5bt_tags_{}", suffix());
    let (pool, owned) = (app.db.clone(), category.clone());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE category_id = $1",
            "DELETE FROM category WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
        }
    });
    sqlx::query(
        "INSERT INTO category (id, label, hierarchy, weight, tag_type) \
         VALUES ($1, 'Tags', 0, 0, $2)",
    )
    .bind(&category)
    .bind(item_type)
    .execute(&app.db)
    .await
    .expect("create the category");
    app.state.categories().invalidate_cache(&category);
    let tag = items
        .create_tag(
            trovato_kernel::content::tag_kind::NewTag {
                category_id: category,
                label: "Born".to_string(),
                description: None,
                slug: None,
                weight: None,
                parent_ids: Vec::new(),
                owner_key: None,
                fields: Default::default(),
            },
            &admin(),
        )
        .await
        .expect("create the tag");
    items
        .translate(tag.id, "it", "Nato", &json!({}), &admin())
        .await
        .expect("translate the tag");
    assert!(items.delete_tag(tag.id, &admin()).await.expect("delete it"));
}

/// Create, update and delete one item of `item_type`.
async fn make_and_drop(items: &ItemService, item_type: &str) {
    let item = items
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: "Born".to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create the item");
    assert!(items.delete(item.id, &admin()).await.expect("delete it"));
}

/// A plugin that names `media` hears each tap of a media item once, and of a
/// content item as before, every payload saying its kind; nothing of a kind it
/// did not name; and it is never asked whether a media item may be seen.
#[test]
fn a_plugin_that_names_media_hears_each_tap_once_with_the_kind() {
    run_test(async {
        let app = shared_app().await;
        ensure_log(&app.db).await;
        common::ensure_translation_table(app);
        let items = service_from(app, &copy_naming(&["media"]));

        for kind in ["media", "content"] {
            let item_type = type_of(app, kind).await;
            let item = live_a_life(&items, &item_type).await;
            let recorded = heard(&app.db, &item_type).await;
            if kind == "media" {
                assert_eq!(taps(&recorded), LIFE, "each once, and no access question");
            } else {
                let writes: Vec<&str> = taps(&recorded)
                    .into_iter()
                    .filter(|t| *t != "access")
                    .collect();
                assert_eq!(writes, LIFE);
            }
            for (tap, payload) in &recorded {
                assert_eq!(payload["kind"], kind, "{tap}: {payload}");
                if tap != "access" {
                    let mut rest = payload.as_object().unwrap().clone();
                    rest.remove("kind");
                    let mut keys: Vec<String> = rest.keys().cloned().collect();
                    keys.sort();
                    assert_eq!(keys, keys_of(&item, tap), "{tap}: only `kind` is added");
                }
            }
        }

        let tag = type_of(app, "tag").await;
        make_and_drop_tag(app, &items, &tag).await;
        let of_tag = heard(&app.db, &tag).await;
        assert!(of_tag.is_empty(), "a kind not named: {:?}", taps(&of_tag));
    });
}

/// No item tap hears of a tag, or of its translation, whatever the manifest
/// names: the category tag taps tell of both.
#[test]
fn a_plugin_that_names_tag_hears_no_item_tap_of_a_translated_tag() {
    run_test(async {
        let app = shared_app().await;
        ensure_log(&app.db).await;
        common::ensure_translation_table(app);
        let items = service_from(app, &copy_naming(&["tag"]));
        let tag = type_of(app, "tag").await;
        make_and_drop_tag(app, &items, &tag).await;
        let of_tag = heard(&app.db, &tag).await;
        assert!(of_tag.is_empty(), "{:?}", taps(&of_tag));
    });
}

/// Access is asked of a plugin about a content item, and never about another
/// kind's, whatever the manifest names.
#[test]
fn naming_a_kind_asks_the_plugin_for_no_access_answer() {
    run_test(async {
        let app = shared_app().await;
        ensure_log(&app.db).await;
        let items = service_from(app, &copy_naming(&["media", "tag", "form", "profile"]));
        let viewer = UserContext::authenticated(Uuid::now_v7(), vec!["access content".into()]);
        for kind in ["content", "media", "tag", "form", "profile"] {
            if kind == "profile" {
                let (account, id) = person(app).await;
                let marks = [account.to_string(), id.to_string()];
                forget_heard(&app.db, &marks);
                let item = items.load(id).await.unwrap().unwrap();
                assert!(!items.check_access(&item, "view", &viewer).await.unwrap());
                let asked = heard_naming(&app.db, &marks).await;
                assert!(asked.is_empty(), "{:?}", taps(&asked));
                continue;
            }
            let item_type = type_of(app, kind).await;
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields) VALUES ($1, $2, 'asked', 0, $3, 1, 1, $4, '{}'::jsonb)",
            )
            .bind(id)
            .bind(&item_type)
            .bind(Uuid::nil())
            .bind(LIVE_STAGE_ID)
            .execute(&app.db)
            .await
            .unwrap();
            let item = items.load(id).await.unwrap().unwrap();
            assert!(!items.check_access(&item, "view", &viewer).await.unwrap());
            let asked = heard(&app.db, &item_type).await;
            if kind == "content" {
                assert_eq!(taps(&asked), ["access"]);
                assert_eq!(asked[0].1["kind"], "content");
            } else {
                assert!(asked.is_empty(), "{kind}: {:?}", taps(&asked));
            }
        }
    });
}

/// A plugin that names `comment` hears of comments through the item taps too,
/// with the kind, beside the comment taps every plugin has.
#[test]
fn a_plugin_that_names_comment_hears_of_comments() {
    run_test(async {
        let app = shared_app().await;
        ensure_log(&app.db).await;
        let items = service_from(app, &copy_naming(&["comment"]));
        let silent = content_plugin(app);
        let page = type_of(app, "content").await;
        for (service, expect) in [
            (&items, vec!["insert", "update", "delete"]),
            (&silent, Vec::new()),
        ] {
            let host = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields, comment_mode) \
                 VALUES ($1, $2, 'host', 1, $3, 1, 1, $4, '{}'::jsonb, 'open')",
            )
            .bind(host)
            .bind(&page)
            .bind(Uuid::nil())
            .bind(LIVE_STAGE_ID)
            .execute(&app.db)
            .await
            .unwrap();
            let (pool, owned) = (app.db.clone(), host);
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE host_id = $1")
                    .bind(owned)
                    .execute(&pool)
                    .await;
            });
            let comment = service
                .create_comment(
                    trovato_kernel::content::comment_kind::NewComment {
                        host_id: host,
                        parent_id: None,
                        subject: None,
                        body: Some("heard".to_string()),
                        body_format: None,
                    },
                    &admin(),
                )
                .await
                .expect("comment")
                .comment
                .id;
            service
                .update_comment(
                    comment,
                    trovato_kernel::content::comment_kind::CommentChange {
                        status: Some(0),
                        ..Default::default()
                    },
                    &admin(),
                )
                .await
                .expect("change the comment");
            assert!(service.delete(comment, &admin()).await.expect("delete it"));
            // Other tests' comments are of the same type, so these are found
            // by their id.
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT tap, payload FROM tit_log \
                 WHERE item_type = 'comment' AND payload LIKE '%' || $1 || '%' ORDER BY id",
            )
            .bind(comment.to_string())
            .fetch_all(&app.db)
            .await
            .unwrap();
            sqlx::query("DELETE FROM tit_log WHERE payload LIKE '%' || $1 || '%'")
                .bind(comment.to_string())
                .execute(&app.db)
                .await
                .unwrap();
            let taps: Vec<&str> = rows.iter().map(|(tap, _)| tap.as_str()).collect();
            assert_eq!(taps, expect);
            for (tap, payload) in &rows {
                let payload: Value = serde_json::from_str(payload).unwrap();
                assert_eq!(payload["kind"], "comment", "{tap}: {payload}");
                assert_eq!(payload["id"], comment.to_string(), "{tap}");
            }
        }
    });
}

/// A server whose enabled plugin names a kind the site does not have refuses
/// the plugin when it loads, naming both, and starts without it.
#[test]
fn an_unknown_kind_is_refused_when_the_plugin_loads() {
    run_test(async {
        let dir = copy_naming(&["media", "medai"]);
        let handle = common::shared_runtime_handle();
        let server = std::thread::spawn(move || {
            handle.block_on(common::boot_with_plugins_enabled(
                &[PLUGIN],
                move |config| config.plugins_dirs = vec![dir],
            ))
        })
        .join()
        .expect("the server starts");
        let runtime = server.state.plugin_runtime();
        assert!(
            runtime.get_plugin(PLUGIN).is_none(),
            "the plugin is not loaded"
        );
        let errors: Vec<String> = runtime
            .load_errors()
            .iter()
            .map(|e| format!("{}: {}", e.plugin, e.error))
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains(PLUGIN) && errors[0].contains("\"medai\""),
            "the refusal names the plugin and the kind: {errors:?}"
        );
    });
}

/// A name that cannot be a kind's is refused by the manifest itself.
#[test]
fn a_name_no_kind_can_have_is_refused_in_the_manifest() {
    run_test(async {
        let dir = copy_naming(&["Not A Kind"]);
        let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
        let error = runtime.load_plugin(&dir.join(PLUGIN)).expect_err("refused");
        let text = format!("{error:#}");
        assert!(
            text.contains(PLUGIN) && text.contains("Not A Kind"),
            "{text}"
        );
    });
}

/// A command that loads plugins for the field kinds they declare refuses one
/// that names an unknown kind, as a server does: its tap does not run.
#[test]
fn a_command_loads_no_plugin_that_names_an_unknown_kind() {
    const DECLARES: &str = "trovato_field_kind_ref";
    run_test(async {
        let app = shared_app().await;
        let enabled = std::collections::HashSet::from([DECLARES.to_string()]);
        for (kind, declared) in [("media", true), ("medai", false)] {
            let dir = common::plugin_copy::copy_with_manifest(DECLARES, |manifest| {
                format!("item_tap_kinds = [\"{kind}\"]\n{manifest}")
            });
            let owned = dir.clone();
            defer_cleanup(move || async move {
                let _ = std::fs::remove_dir_all(owned);
            });
            let kinds =
                trovato_kernel::content::field_kinds::load_for_cli(&app.db, &[dir], &enabled).await;
            assert_eq!(!kinds.is_empty(), declared, "{kind}");
        }
    });
}

/// A plugin that asked for menu links is told of one as it is, but for the keys
/// only the kernel reads (`_path`, `_plugin`, `_under`): how a link was written and
/// whose it is are in no payload, of any tap, and a plugin that writes the link
/// back as it was told of it loses none of them.
#[test]
fn no_payload_has_the_kernels_own_keys_of_a_menu_link() {
    run_test(async {
        let app = shared_app().await;
        ensure_log(&app.db).await;
        let items = service_from(app, &copy_naming(&["menu_link"]));
        // Every site's links are of one type, so what is heard is asked for by this link:
        // its id, and its title for the presave, which is given no id.
        let title = format!("Told {}", suffix());
        let again = format!("Told again {}", suffix());
        let path = format!("/told-{}", suffix());
        let link = items
            .create_menu_link(
                trovato_kernel::content::menu_link_kind::NewMenuLink::new(
                    "main",
                    &title,
                    json!({ "uri": path }),
                ),
                &admin(),
            )
            .await
            .expect("a menu link");
        let id = link.id;
        let marks = [id.to_string(), title.clone(), again.clone()];
        forget_heard(&app.db, &marks);
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&db)
                .await;
        });
        sqlx::query(
            "UPDATE item SET fields = fields || jsonb_build_object('_path', $2::text, \
             '_plugin', 'trovato_blog', '_under', $1::text) WHERE id = $1",
        )
        .bind(id)
        .bind(&path)
        .execute(&app.db)
        .await
        .expect("give it the kernel's keys");
        items.invalidate(id);

        let change = |title: &str| UpdateItem {
            title: Some(title.to_string()),
            ..serde_json::from_value(json!({})).unwrap()
        };
        items
            .update(id, change(&again), &admin())
            .await
            .expect("change it")
            .expect("the link");
        // What a listing, a tool and a plugin's `get-item` read.
        let stored = Item::find_by_id(&app.db, id)
            .await
            .unwrap()
            .expect("the link");
        let shown = items
            .filter_page_for_view(vec![stored], &admin(), "view", 1)
            .await;
        assert_eq!(shown.len(), 1);
        let seen = serde_json::to_string(&shown).unwrap();
        let stored: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        for key in ["_path", "_plugin", "_under"] {
            assert!(stored.get(key).is_some(), "{key} is still stored: {stored}");
            assert!(
                !seen.contains(&format!("\"{key}\"")),
                "{key} is shown: {seen}"
            );
        }
        assert!(items.delete(id, &admin()).await.expect("delete it"));

        let heard = heard_naming(&app.db, &marks).await;
        let taps: Vec<&str> = heard.iter().map(|(tap, _)| tap.as_str()).collect();
        assert_eq!(taps, ["presave", "insert", "presave", "update", "delete"]);
        for (tap, payload) in &heard {
            let payload = payload.to_string();
            for key in ["_path", "_plugin", "_under"] {
                assert!(
                    !payload.contains(&format!("\"{key}\"")),
                    "{tap} was sent {key}: {payload}"
                );
            }
        }
    });
}
