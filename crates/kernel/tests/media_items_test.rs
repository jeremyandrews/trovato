// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Media are items (BG15 part 2a): a kind `media`, the five default media
//! types `trovato_media` installs, the metadata a media item's source writes
//! on save, the media item that owns every file a `File` value attaches, and
//! that ownership in the item reference index.
//!
//! Every writer of a `File` value is driven here: `ItemService`, a plugin's
//! `save-item` (`test_item_writer`), `trovato import` and config import of
//! items. Each test owns its uploader, its content type, its files (row and
//! stored bytes) and every item it makes, the media items its files made
//! included, and removes them when it ends. The five default types are the
//! plugin's own configuration: installed once, by the plugin's migration, and
//! left in place as the plugin's other rows (its gather, its alias) are.
//!
//! Requires Postgres + Redis (the shared `TestApp`) and the built plugins.

mod common;

use std::sync::{Arc, Mutex};

use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateItemType, Item, ItemType, UpdateItem};
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use uuid::Uuid;

/// The five default media types, with the source and source field of each.
const DEFAULT_TYPES: [(&str, &str, &str); 5] = [
    ("image", "image", "file"),
    ("document", "file", "file"),
    ("video", "video_file", "file"),
    ("audio", "audio_file", "file"),
    ("remote_video", "oembed", "url"),
];

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A PNG of `width` by `height` pixels.
fn png(width: u32, height: u32) -> Vec<u8> {
    let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(width, height));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Install `trovato_media`'s configuration (its migrations) and enable it,
/// then read the types again so the registry knows the media types.
async fn media_enabled(app: &TestApp) {
    common::ensure_plugin_tables(app, "trovato_media");
    app.ensure_plugin_enabled("trovato_media").await;
    app.state
        .content_types()
        .reload_from_db()
        .await
        .expect("reload the types");
}

/// What one test made: removed, in order, when it ends.
#[derive(Clone)]
struct Fixture {
    app: &'static TestApp,
    sfx: String,
    uploader: Uuid,
    items: Arc<Mutex<Vec<Uuid>>>,
    files: Arc<Mutex<Vec<Uuid>>>,
    types: Arc<Mutex<Vec<String>>>,
    stages: Arc<Mutex<Vec<Uuid>>>,
}

impl Fixture {
    async fn new(app: &'static TestApp) -> Self {
        media_enabled(app).await;
        let sfx = suffix();
        let name = format!("bg15ca_up_{sfx}");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let uploader = common::user_id_of(app, &name).await;
        let fixture = Self {
            app,
            sfx,
            uploader,
            items: Arc::default(),
            files: Arc::default(),
            types: Arc::default(),
            stages: Arc::default(),
        };
        let deferred = fixture.clone();
        defer_cleanup(move || async move { deferred.cleanup().await });
        fixture
    }

    /// Remove every item made (the media items the files made included),
    /// then the files with their stored bytes, the types, the stages and
    /// the uploader.
    async fn cleanup(&self) {
        let db = &self.app.db;
        let files = self.files.lock().unwrap().clone();
        let mut items = self.items.lock().unwrap().clone();
        let owners: Vec<Uuid> = sqlx::query_scalar(
            "SELECT media_id FROM file_managed WHERE id = ANY($1) AND media_id IS NOT NULL",
        )
        .bind(&files)
        .fetch_all(db)
        .await
        .unwrap_or_default();
        items.extend(owners);
        let types = self.types.lock().unwrap().clone();
        let of_types: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = ANY($1)")
            .bind(&types)
            .fetch_all(db)
            .await
            .unwrap_or_default();
        items.extend(of_types);
        let by_uploader: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1")
            .bind(self.uploader)
            .fetch_all(db)
            .await
            .unwrap_or_default();
        items.extend(by_uploader);
        for sql in [
            "DELETE FROM url_alias WHERE source = ANY(SELECT '/item/' || id::text FROM unnest($1::uuid[]) AS t(id))",
            "DELETE FROM stage_item_revision WHERE item_id = ANY($1)",
            "UPDATE item SET current_revision_id = NULL WHERE id = ANY($1)",
            "DELETE FROM item_revision WHERE item_id = ANY($1)",
            "DELETE FROM item WHERE id = ANY($1)",
        ] {
            let _ = sqlx::query(sql).bind(&items).execute(db).await;
        }
        for id in &files {
            let _ = self.app.state.files().delete(*id).await;
        }
        let _ = sqlx::query("DELETE FROM file_managed WHERE id = ANY($1)")
            .bind(&files)
            .execute(db)
            .await;
        for name in &types {
            self.app.state.content_types().invalidate(name);
        }
        let _ = sqlx::query("DELETE FROM item_type WHERE type = ANY($1)")
            .bind(&types)
            .execute(db)
            .await;
        let stages = self.stages.lock().unwrap().clone();
        for stage in stages {
            let _ = sqlx::query("DELETE FROM stage_config WHERE tag_id = $1")
                .bind(stage)
                .execute(db)
                .await;
            let _ = sqlx::query("DELETE FROM category_tag WHERE id = $1")
                .bind(stage)
                .execute(db)
                .await;
        }
        let _ = sqlx::query("DELETE FROM user_roles WHERE user_id = $1")
            .bind(self.uploader)
            .execute(db)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(self.uploader)
            .execute(db)
            .await;
    }

    fn own_item(&self, id: Uuid) {
        self.items.lock().unwrap().push(id);
    }

    /// Upload `data` as the uploader: a temporary file, row and bytes.
    async fn upload(&self, filename: &str, mime: &str, data: &[u8]) -> Uuid {
        let up = self
            .app
            .state
            .files()
            .upload(self.uploader, filename, mime, data)
            .await
            .expect("upload the file");
        self.files.lock().unwrap().push(up.id);
        up.id
    }

    /// A content type of the test's own with one `File` field, `field_image`.
    async fn content_type(&self, label: &str) -> String {
        let name = format!("bg15ca_{label}_{}", self.sfx);
        self.types.lock().unwrap().push(name.clone());
        self.app
            .state
            .content_types()
            .replace(
                &name,
                &name,
                None,
                json!({ "fields": [
                    { "field_name": "field_image", "field_type": "File", "label": "Image" }
                ] }),
            )
            .await
            .expect("register the type");
        name
    }

    /// Create an item through `ItemService`, as the administrator.
    async fn create(
        &self,
        item_type: &str,
        fields: Value,
        stage: Option<Uuid>,
    ) -> Result<Item, anyhow::Error> {
        let created = self
            .app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.to_string(),
                    title: format!("bg15ca {}", suffix()),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(fields),
                    stage_id: stage,
                    language: None,
                    log: None,
                },
                &admin(),
            )
            .await;
        if let Ok(item) = &created {
            self.own_item(item.id);
        }
        created
    }

    async fn stage(&self) -> Uuid {
        let stage = common::create_test_stage(self.app, "bg15ca").await;
        self.stages.lock().unwrap().push(stage);
        stage
    }
}

fn set_fields(fields: Value) -> UpdateItem {
    UpdateItem {
        title: None,
        status: None,
        promote: None,
        sticky: None,
        fields: Some(fields),
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    }
}

/// The media item that owns `file`, if any.
async fn owner_of(app: &TestApp, file: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
        .bind(file)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The items of a media type whose source field holds `file`.
async fn media_items_holding(app: &TestApp, file: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT i.id FROM item i JOIN item_kind k ON k.code = i.kind \
         WHERE k.name = 'media' AND i.fields ->> 'file' = $1::text ORDER BY i.id",
    )
    .bind(file)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// `(target, field)` of every `item_reference` row of `source`.
async fn references_of(app: &TestApp, source: Uuid) -> Vec<(Uuid, String)> {
    sqlx::query_as(
        "SELECT target_id, field FROM item_reference WHERE source_id = $1 ORDER BY target_id, field",
    )
    .bind(source)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// Assert `file` is owned by exactly one media item, an unpublished `image`
/// item authored by the uploader and titled from the file name, and return it.
async fn assert_one_owner(fixture: &Fixture, file: Uuid, filename: &str) -> Uuid {
    let app = fixture.app;
    let owner = owner_of(app, file).await.expect("the file has an owner");
    assert_eq!(
        media_items_holding(app, file).await,
        vec![owner],
        "exactly one media item holds the file, and it owns it"
    );
    let (item_type, status, author, title, kind): (String, i16, Uuid, String, i16) =
        sqlx::query_as("SELECT type, status, author_id, title, kind FROM item WHERE id = $1")
            .bind(owner)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(item_type, "image");
    assert_eq!(status, 0, "the media item is unpublished");
    assert_eq!(author, fixture.uploader, "the media item is the uploader's");
    assert_eq!(
        title, filename,
        "the media item is titled from the file name"
    );
    assert_eq!(kind, 5, "the media item is of kind media");
    owner
}

// =============================================================================
// The kind and the types
// =============================================================================

#[test]
fn media_is_a_kind_row_and_trovato_media_installs_the_five_types() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;

        let (code, searchable): (i16, bool) =
            sqlx::query_as("SELECT code, searchable FROM item_kind WHERE name = 'media'")
                .fetch_one(&app.db)
                .await
                .expect("media is a row of item_kind");
        assert_eq!((code, searchable), (5, false));

        for (name, source, field) in DEFAULT_TYPES {
            let row = ItemType::find_by_type(&app.db, name)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("the {name} type is installed"));
            assert_eq!(row.kind, "media", "{name}");
            assert_eq!(row.settings["media"]["source"], json!(source), "{name}");
            assert_eq!(
                row.settings["media"]["source_field"],
                json!(field),
                "{name}"
            );
            trovato_kernel::content::media::check_type_settings(name, &row.settings)
                .unwrap_or_else(|e| panic!("{name}: {e:#}"));
            assert_eq!(app.state.content_types().kind_of(name), "media");
        }

        // A media type naming no known source is refused, and so is one whose
        // source field is not of the source's kind; nothing is written.
        let file_field = json!({ "field_name": "file", "field_type": "File", "label": "File" });
        let text_field = json!({ "field_name": "file", "field_type": { "Text": { "max_length": null } }, "label": "File" });
        for (label, fields, source) in [
            ("unknown", file_field.clone(), "no_such_source"),
            ("wrongkind", text_field, "image"),
        ] {
            let name = format!("bg15ca_{label}_{}", fixture.sfx);
            fixture.types.lock().unwrap().push(name.clone());
            let refused = ItemType::create(
                &app.db,
                CreateItemType {
                    type_name: name.clone(),
                    label: name.clone(),
                    description: None,
                    has_title: Some(true),
                    title_label: None,
                    plugin: "core".to_string(),
                    settings: Some(json!({
                        "fields": [fields],
                        "media": { "source": source, "source_field": "file" }
                    })),
                    kind: "media".to_string(),
                },
            )
            .await;
            assert!(refused.is_err(), "{label}: the type is refused");
            assert!(
                ItemType::find_by_type(&app.db, &name)
                    .await
                    .unwrap()
                    .is_none()
            );
        }

        // A site may add a media type of its own on any source.
        let own = format!("bg15ca_own_{}", fixture.sfx);
        fixture.types.lock().unwrap().push(own.clone());
        let made = ItemType::create(
            &app.db,
            CreateItemType {
                type_name: own.clone(),
                label: own.clone(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(json!({
                    "fields": [file_field],
                    "media": { "source": "file", "source_field": "file" }
                })),
                kind: "media".to_string(),
            },
        )
        .await
        .expect("a media type on a known source is saved");
        assert_eq!(made.kind, "media");
    });
}

// =============================================================================
// Metadata on save
// =============================================================================

#[test]
fn an_image_and_a_document_get_their_metadata_and_own_their_files() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;

        let bytes = png(40, 30);
        let file = fixture
            .upload("bg15ca-photo.png", "image/png", &bytes)
            .await;
        let image = fixture
            .create(
                "image",
                json!({ "file": file.to_string(), "alt": "A photo" }),
                None,
            )
            .await
            .expect("create the image");
        assert_eq!(image.fields["width"], json!(40));
        assert_eq!(image.fields["height"], json!(30));
        assert_eq!(image.fields["mime"], json!("image/png"));
        assert_eq!(image.fields["filesize"], json!(bytes.len()));
        assert_eq!(owner_of(app, file).await, Some(image.id));
        assert_eq!(media_items_holding(app, file).await, vec![image.id]);
        assert!(
            references_of(app, image.id).await.is_empty(),
            "no reference row for a media item's own source field"
        );

        let text = b"bg15ca document body".to_vec();
        let doc_file = fixture
            .upload("bg15ca-notes.txt", "text/plain", &text)
            .await;
        let document = fixture
            .create("document", json!({ "file": doc_file.to_string() }), None)
            .await
            .expect("create the document");
        assert_eq!(document.fields["mime"], json!("text/plain"));
        assert_eq!(document.fields["filesize"], json!(text.len()));
        assert!(document.fields.get("width").is_none_or(Value::is_null));
        assert_eq!(owner_of(app, doc_file).await, Some(document.id));

        // A file the reader cannot parse saves, with its dimensions empty. An
        // upload refuses a malformed image, so a valid one is stored and its
        // bytes then replaced in the store.
        let broken = fixture
            .upload("bg15ca-broken.png", "image/png", &png(4, 4))
            .await;
        let uri: String = sqlx::query_scalar("SELECT uri FROM file_managed WHERE id = $1")
            .bind(broken)
            .fetch_one(&app.db)
            .await
            .unwrap();
        app.state
            .files()
            .storage()
            .write(&uri, b"not an image after all")
            .await
            .expect("replace the stored bytes");
        let unreadable = fixture
            .create(
                "image",
                json!({ "file": broken.to_string(), "alt": "Unreadable" }),
                None,
            )
            .await
            .expect("an unreadable image still saves");
        assert!(unreadable.fields.get("width").is_none_or(Value::is_null));
        assert_eq!(unreadable.fields["mime"], json!("image/png"));
    });
}

// =============================================================================
// Every writer adopts the files it attaches
// =============================================================================

#[test]
fn an_item_service_save_adopts_its_file_once_and_indexes_the_usage() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let post = fixture.content_type("svc").await;
        let file = fixture
            .upload("bg15ca-svc.png", "image/png", &png(8, 8))
            .await;
        let fields = json!({ "field_image": file.to_string() });

        let item = fixture
            .create(&post, fields.clone(), None)
            .await
            .expect("create the post");
        let owner = assert_one_owner(&fixture, file, "bg15ca-svc.png").await;
        assert_eq!(
            references_of(app, item.id).await,
            vec![(owner, "field_image".to_string())]
        );
        assert!(references_of(app, owner).await.is_empty());

        app.state
            .items()
            .update(item.id, set_fields(fields), &admin())
            .await
            .expect("save the post again")
            .expect("the post exists");
        assert_eq!(
            assert_one_owner(&fixture, file, "bg15ca-svc.png").await,
            owner
        );
        assert_eq!(
            references_of(app, item.id).await,
            vec![(owner, "field_image".to_string())]
        );
    });
}

/// An item service whose dispatcher has `test_item_writer` loaded, so a
/// plugin's `save-item` reaches it. Loaded into this service only.
fn plugin_writer(
    app: &TestApp,
) -> (
    Arc<trovato_kernel::tap::TapDispatcher>,
    RequestServices,
    Arc<trovato_kernel::content::ItemService>,
) {
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{TapDispatcher, TapRegistry};

    let name = "test_item_writer";
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    runtime
        .load_plugin(&common::project_root().join("plugins").join(name))
        .unwrap_or_else(|e| panic!("load the {name} fixture (build the plugins first): {e:#}"));
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(Arc::clone(&runtime));
    let items = Arc::new(trovato_kernel::content::ItemService::new(
        app.db.clone(),
        Arc::clone(&dispatcher),
        services.clone(),
        std::time::Duration::from_secs(60),
        Default::default(),
    ));
    services.set_item_service(&items);
    (dispatcher, services, items)
}

#[test]
fn a_plugin_save_item_adopts_its_file_once() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let post = fixture.content_type("plugin").await;
        let file = fixture
            .upload("bg15ca-plugin.png", "image/png", &png(8, 8))
            .await;
        let fields = json!({ "field_image": file.to_string() });
        let (dispatcher, services, items) = plugin_writer(app);
        let payload = json!({
            "type": post, "title": "bg15ca plugin", "fields": fields, "keep": true
        });
        let result = dispatcher
            .dispatch_to_plugin(
                "tap_queue_worker",
                &payload.to_string(),
                "test_item_writer",
                RequestState::new(admin(), services.clone()),
            )
            .await
            .expect("the fixture ran");
        let out: Value = serde_json::from_str(&result.output).unwrap();
        let id: Uuid = out["id"]
            .as_str()
            .unwrap_or_else(|| panic!("the plugin created an item: {out}"))
            .parse()
            .unwrap();
        fixture.own_item(id);
        let owner = assert_one_owner(&fixture, file, "bg15ca-plugin.png").await;
        assert_eq!(
            references_of(app, id).await,
            vec![(owner, "field_image".to_string())]
        );

        items
            .update(id, set_fields(fields.clone()), &admin())
            .await
            .expect("save the item again")
            .expect("the item exists");
        assert_eq!(
            assert_one_owner(&fixture, file, "bg15ca-plugin.png").await,
            owner
        );

        // The plugin saves the same file again, in a second item: the file
        // keeps its one owner, which both items use.
        let result = dispatcher
            .dispatch_to_plugin(
                "tap_queue_worker",
                &payload.to_string(),
                "test_item_writer",
                RequestState::new(admin(), services.clone()),
            )
            .await
            .expect("the fixture ran again");
        let out: Value = serde_json::from_str(&result.output).unwrap();
        let second: Uuid = out["id"]
            .as_str()
            .unwrap_or_else(|| panic!("the plugin created a second item: {out}"))
            .parse()
            .unwrap();
        fixture.own_item(second);
        assert_ne!(second, id);
        assert_eq!(
            assert_one_owner(&fixture, file, "bg15ca-plugin.png").await,
            owner
        );
        assert_eq!(
            references_of(app, second).await,
            vec![(owner, "field_image".to_string())]
        );
    });
}

fn import_line(id: Uuid, item_type: &str, fields: &Value) -> Value {
    json!({
        "type": "item", "id": id, "item_type": item_type, "title": format!("bg15ca {id}"),
        "author_id": Uuid::nil(), "created": 1_388_534_400_i64, "changed": 1_388_534_400_i64,
        "status": 1, "fields": fields
    })
}

#[test]
fn trovato_import_adopts_its_file_once() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let post = fixture.content_type("import").await;
        let file = fixture
            .upload("bg15ca-import.png", "image/png", &png(8, 8))
            .await;
        let id = Uuid::now_v7();
        fixture.own_item(id);
        let fields = json!({ "field_image": file.to_string() });
        let text = format!("{}\n", import_line(id, &post, &fields));
        trovato_kernel::import::import(&app.state, text.as_bytes(), false)
            .await
            .expect("the import");
        let owner = assert_one_owner(&fixture, file, "bg15ca-import.png").await;
        assert_eq!(
            references_of(app, id).await,
            vec![(owner, "field_image".to_string())]
        );

        // The same record again, and once more with a changed title.
        trovato_kernel::import::import(&app.state, text.as_bytes(), false)
            .await
            .expect("the second import");
        let mut retitled = import_line(id, &post, &fields);
        retitled["title"] = json!("bg15ca retitled");
        trovato_kernel::import::import(&app.state, format!("{retitled}\n").as_bytes(), false)
            .await
            .expect("the third import");
        assert_eq!(
            assert_one_owner(&fixture, file, "bg15ca-import.png").await,
            owner
        );
    });
}

fn config_item(
    id: Uuid,
    item_type: &str,
    title: &str,
    fields: &Value,
) -> trovato_kernel::config_storage::ConfigEntity {
    let item: trovato_kernel::config_storage::ConfigItem = serde_json::from_value(json!({
        "id": id, "type": item_type, "title": title, "fields": fields,
    }))
    .expect("a config item");
    trovato_kernel::config_storage::ConfigEntity::Item(item)
}

#[test]
fn a_config_import_of_an_item_adopts_its_file_once() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let post = fixture.content_type("config").await;
        let file = fixture
            .upload("bg15ca-config.png", "image/png", &png(8, 8))
            .await;
        let id = Uuid::now_v7();
        fixture.own_item(id);
        let fields = json!({ "field_image": file.to_string() });
        app.config_storage()
            .save(&config_item(id, &post, "bg15ca config", &fields))
            .await
            .expect("the config import");
        let owner = assert_one_owner(&fixture, file, "bg15ca-config.png").await;
        assert_eq!(
            references_of(app, id).await,
            vec![(owner, "field_image".to_string())]
        );

        app.config_storage()
            .save(&config_item(id, &post, "bg15ca config again", &fields))
            .await
            .expect("the second config import");
        assert_eq!(
            assert_one_owner(&fixture, file, "bg15ca-config.png").await,
            owner
        );
    });
}

// =============================================================================
// Live only
// =============================================================================

#[test]
fn a_media_item_is_refused_in_a_stage() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let stage = fixture.stage().await;

        let file = fixture
            .upload("bg15ca-staged.png", "image/png", &png(4, 4))
            .await;
        let refused = fixture
            .create(
                "image",
                json!({ "file": file.to_string(), "alt": "Staged" }),
                Some(stage),
            )
            .await;
        let error = refused.expect_err("a media item is not made in a stage");
        assert!(
            format!("{error:#}").contains("Live"),
            "the refusal says media are Live only: {error:#}"
        );
        assert_eq!(owner_of(app, file).await, None, "nothing was written");

        let live = fixture
            .create(
                "image",
                json!({ "file": file.to_string(), "alt": "On Live" }),
                Some(LIVE_STAGE_ID),
            )
            .await
            .expect("a media item is made on Live");
        let refused = app
            .state
            .items()
            .update_in_stage(
                live.id,
                set_fields(json!({ "file": file.to_string(), "alt": "in a stage" })),
                stage,
                &admin(),
            )
            .await;
        let error = refused.expect_err("a media item is not edited in a stage");
        assert!(format!("{error:#}").contains("Live"), "{error:#}");
        let pending: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM stage_item_revision WHERE item_id = $1")
                .bind(live.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(pending, 0, "no stage revision was written");
    });
}

// =============================================================================
// One owner per file, whatever the writer
// =============================================================================

/// Delete item `id` with its revisions, as an item delete leaves the database.
async fn delete_item_rows(app: &TestApp, id: Uuid) {
    for sql in [
        "UPDATE item SET current_revision_id = NULL WHERE id = $1",
        "DELETE FROM item_revision WHERE item_id = $1",
        "DELETE FROM item WHERE id = $1",
    ] {
        sqlx::query(sql).bind(id).execute(&app.db).await.unwrap();
    }
}

#[test]
fn adoption_does_not_wait_on_a_file_references_key_share_lock() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let post = fixture.content_type("lock").await;
        let item = fixture
            .create(&post, json!({}), None)
            .await
            .expect("create the post");
        let file = fixture
            .upload("bg15ca-lock.png", "image/png", &png(4, 4))
            .await;

        // Another write attaching the same file holds what its file
        // reference's foreign key takes: a key share lock on the file's row.
        let mut other = app.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM file_managed WHERE id = $1 FOR KEY SHARE")
            .bind(file)
            .execute(&mut *other)
            .await
            .unwrap();

        // This write's adoption does not wait on it: two writes of one file
        // cannot each hold the key share lock and wait for the other's.
        let mut tx = app.db.begin().await.unwrap();
        sqlx::query("SET LOCAL lock_timeout = '10s'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let fields = json!({ "field_image": file.to_string() });
        let made = trovato_kernel::content::media::adopt_files(
            &mut tx,
            trovato_kernel::content::item_write::ItemRow {
                id: item.id,
                item_type: &post,
                fields: &fields,
                menu: None,
            },
            &[file],
            &trovato_kernel::file::address::Named::default(),
            None,
            None,
        )
        .await
        .expect("adoption does not wait on a key share lock");
        tx.commit().await.unwrap();
        other.rollback().await.unwrap();
        assert_eq!(made.len(), 1);
        assert_eq!(owner_of(app, file).await, Some(made[0]));
    });
}

#[test]
fn an_unchanged_save_indexes_the_media_item_it_makes() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let post = fixture.content_type("resave").await;
        let file = fixture
            .upload("bg15ca-resave.png", "image/png", &png(8, 8))
            .await;
        let fields = json!({ "field_image": file.to_string() });
        let item = fixture
            .create(&post, fields.clone(), None)
            .await
            .expect("create the post");
        let first = assert_one_owner(&fixture, file, "bg15ca-resave.png").await;

        // A file attached before media were items: no owner, no usage row.
        delete_item_rows(app, first).await;
        assert_eq!(owner_of(app, file).await, None);
        assert!(references_of(app, item.id).await.is_empty());

        // A save that leaves the values as they were gives the file its
        // media item, and the index the item's usage of it.
        app.state
            .items()
            .update(item.id, set_fields(fields), &admin())
            .await
            .expect("save the post unchanged")
            .expect("the post exists");
        let owner = assert_one_owner(&fixture, file, "bg15ca-resave.png").await;
        assert_ne!(owner, first);
        assert_eq!(
            references_of(app, item.id).await,
            vec![(owner, "field_image".to_string())]
        );
    });
}

#[test]
fn a_media_item_refuses_another_media_items_file_and_a_file_its_source_does_not_take() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;

        let file = fixture
            .upload("bg15ca-taken.png", "image/png", &png(6, 6))
            .await;
        let first = fixture
            .create(
                "image",
                json!({ "file": file.to_string(), "alt": "Described" }),
                None,
            )
            .await
            .expect("create the first image");
        let refused = fixture
            .create(
                "image",
                json!({ "file": file.to_string(), "alt": "Described" }),
                None,
            )
            .await
            .expect_err("a second media item cannot take the file");
        assert!(
            format!("{refused:#}").contains("another media item"),
            "{refused:#}"
        );
        assert_eq!(owner_of(app, file).await, Some(first.id));
        assert_eq!(media_items_holding(app, file).await, vec![first.id]);

        // An image source does not take a text file.
        let text = fixture
            .upload("bg15ca-not-an-image.txt", "text/plain", b"plain words")
            .await;
        let refused = fixture
            .create(
                "image",
                json!({ "file": text.to_string(), "alt": "Words" }),
                None,
            )
            .await
            .expect_err("a text file is not an image");
        assert!(format!("{refused:#}").contains("text/plain"), "{refused:#}");
        assert_eq!(owner_of(app, text).await, None, "nothing was written");
    });
}

#[test]
fn every_writer_computes_a_media_items_metadata_and_checks_its_source() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let wrong = json!({ "width": 1, "height": 1, "mime": "text/plain", "filesize": 0 });

        // `trovato import` of an image with metadata of its own.
        let bytes = png(12, 9);
        let file = fixture.upload("bg15ca-cli.png", "image/png", &bytes).await;
        let id = Uuid::now_v7();
        fixture.own_item(id);
        let mut fields = wrong.clone();
        fields["file"] = json!(file.to_string());
        fields["alt"] = json!("Described");
        let line = format!("{}\n", import_line(id, "image", &fields));
        trovato_kernel::import::import(&app.state, line.as_bytes(), false)
            .await
            .expect("the import");
        let stored = Item::find_by_id(&app.db, id).await.unwrap().unwrap();
        assert_eq!(stored.fields["width"], json!(12));
        assert_eq!(stored.fields["height"], json!(9));
        assert_eq!(stored.fields["mime"], json!("image/png"));
        assert_eq!(stored.fields["filesize"], json!(bytes.len()));
        assert_eq!(stored.stage_id, LIVE_STAGE_ID);
        assert_eq!(owner_of(app, file).await, Some(id));

        // A remote media's address is another site's.
        let remote = Uuid::now_v7();
        fixture.own_item(remote);
        let local = json!({ "url": { "uri": "/item/somewhere", "title": "" } });
        let line = format!("{}\n", import_line(remote, "remote_video", &local));
        trovato_kernel::import::import(&app.state, line.as_bytes(), false)
            .await
            .expect_err("a local address is not a remote media");
        assert!(Item::find_by_id(&app.db, remote).await.unwrap().is_none());

        // Config import of an image with metadata of its own.
        let bytes = png(7, 5);
        let file = fixture
            .upload("bg15ca-cfg-own.png", "image/png", &bytes)
            .await;
        let id = Uuid::now_v7();
        fixture.own_item(id);
        let mut fields = wrong;
        fields["file"] = json!(file.to_string());
        fields["alt"] = json!("Described");
        app.config_storage()
            .save(&config_item(id, "image", "bg15ca config image", &fields))
            .await
            .expect("the config import");
        let stored = Item::find_by_id(&app.db, id).await.unwrap().unwrap();
        assert_eq!(stored.fields["width"], json!(7));
        assert_eq!(stored.fields["height"], json!(5));
        assert_eq!(stored.fields["mime"], json!("image/png"));
        assert_eq!(stored.fields["filesize"], json!(bytes.len()));
        assert_eq!(owner_of(app, file).await, Some(id));

        let remote = Uuid::now_v7();
        fixture.own_item(remote);
        app.config_storage()
            .save(&config_item(remote, "remote_video", "bg15ca local", &local))
            .await
            .expect_err("a local address is not a remote media");
        assert!(Item::find_by_id(&app.db, remote).await.unwrap().is_none());
    });
}

#[test]
fn a_config_import_saves_media_items_before_the_items_that_use_their_files() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let post = fixture.content_type("yaml").await;
        let file = fixture
            .upload("bg15ca-yaml.png", "image/png", &png(8, 8))
            .await;
        // The item that uses the file sorts before its media item.
        let consumer = Uuid::now_v7();
        let media = Uuid::now_v7();
        assert!(consumer < media);
        fixture.own_item(consumer);
        fixture.own_item(media);
        let dir = tempfile::tempdir().expect("a temporary directory");
        std::fs::write(
            dir.path().join(format!("item.{consumer}.yml")),
            format!(
                "id: {consumer}\ntype: {post}\ntitle: bg15ca consumer\nstatus: 1\n\
                 fields:\n  field_image: '{file}'\n"
            ),
        )
        .unwrap();
        std::fs::write(
            dir.path().join(format!("item.{media}.yml")),
            format!(
                "id: {media}\ntype: image\ntitle: bg15ca owner\nstatus: 1\n\
                 fields:\n  file: '{file}'\n  alt: Described\n"
            ),
        )
        .unwrap();

        for round in ["first", "second"] {
            trovato_kernel::config_storage::yaml::import_config(
                app.config_storage().as_ref(),
                &app.db,
                dir.path(),
                false,
            )
            .await
            .unwrap_or_else(|e| panic!("the {round} config import: {e:#}"));
            assert_eq!(owner_of(app, file).await, Some(media), "{round}");
            assert_eq!(media_items_holding(app, file).await, vec![media], "{round}");
            assert_eq!(
                references_of(app, consumer).await,
                vec![(media, "field_image".to_string())],
                "{round}"
            );
            assert!(references_of(app, media).await.is_empty(), "{round}");
        }
    });
}

/// A config import that names a stored image as another media type keeps
/// the image's type (the import refuses only a change of kind), so it is
/// judged by the image's rules: published without alt text, it is refused,
/// and the stored image keeps its alt text.
#[test]
fn a_config_import_under_another_media_type_is_judged_by_the_stored_type() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let file = fixture
            .upload("bg15cb-retyped.png", "image/png", &png(8, 8))
            .await;
        let image = fixture
            .image(file, 1, json!({ "alt": "Described" }))
            .await
            .expect("a published image with alt text");
        let image = image.id;
        let dir = tempfile::tempdir().expect("a temporary directory");
        std::fs::write(
            dir.path().join(format!("item.{image}.yml")),
            format!(
                "id: {image}\ntype: document\ntitle: bg15cb retyped\nstatus: 1\n\
                 fields:\n  file: '{file}'\n"
            ),
        )
        .unwrap();

        let refused = trovato_kernel::config_storage::yaml::import_config(
            app.config_storage().as_ref(),
            &app.db,
            dir.path(),
            false,
        )
        .await
        .expect_err("a published image without alt text, imported as a document");
        let message = format!("{refused:#}");
        assert!(
            message.contains("Alternative text is required when"),
            "refused by the image rule: {message}"
        );
        let (item_type, fields): (String, Value) =
            sqlx::query_as("SELECT type, fields FROM item WHERE id = $1")
                .bind(image)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(item_type, "image");
        assert_eq!(fields["alt"], json!("Described"), "{fields}");
    });
}

#[test]
fn a_media_types_settings_are_checked_on_every_registry_write() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let name = format!("bg15ca_reg_{}", fixture.sfx);
        fixture.types.lock().unwrap().push(name.clone());
        let fields = json!([
            { "field_name": "file", "field_type": "File", "label": "File" },
            { "field_name": "caption", "field_type": { "Text": { "max_length": null } },
              "label": "Caption" }
        ]);
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: name.clone(),
                label: name.clone(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(json!({
                    "fields": fields,
                    "media": { "source": "file", "source_field": "file" }
                })),
                kind: "media".to_string(),
            },
        )
        .await
        .expect("a media type on a known source");
        let registry = app.state.content_types();
        let stored = || async {
            ItemType::find_by_type(&app.db, &name)
                .await
                .unwrap()
                .expect("the type is stored")
        };

        registry
            .replace(
                &name,
                &name,
                None,
                json!({ "fields": fields, "media": { "source": "nope", "source_field": "file" } }),
            )
            .await
            .expect_err("a replaced definition names a known source");
        registry
            .update(
                &name,
                &name,
                None,
                json!({ "media": { "source": "file", "source_field": "caption" } }),
            )
            .await
            .expect_err("a patched source field is of the source's kind");
        registry
            .delete_field(&name, "file")
            .await
            .expect_err("the source field cannot go");
        let row = stored().await;
        assert_eq!(row.kind, "media");
        assert_eq!(
            row.settings["media"],
            json!({ "source": "file", "source_field": "file" })
        );
        assert_eq!(row.settings["fields"].as_array().map(Vec::len), Some(2));

        registry
            .delete_field(&name, "caption")
            .await
            .expect("another field may go");
        assert_eq!(
            stored().await.settings["fields"].as_array().map(Vec::len),
            Some(1)
        );
    });
}

#[test]
fn a_files_deletion_takes_only_the_untouched_media_item_made_for_it() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let post = fixture.content_type("delete").await;
        let exists =
            |id: Uuid| async move { Item::find_by_id(&app.db, id).await.unwrap().is_some() };

        // The media item made for an attached file goes with the file.
        let file = fixture
            .upload("bg15ca-made.png", "image/png", &png(4, 4))
            .await;
        fixture
            .create(&post, json!({ "field_image": file.to_string() }), None)
            .await
            .expect("create the post");
        let made = assert_one_owner(&fixture, file, "bg15ca-made.png").await;
        assert!(app.state.files().delete(file).await.unwrap());
        assert!(
            !exists(made).await,
            "the made media item went with its file"
        );

        // A media item someone published is theirs: it stays.
        let file = fixture
            .upload("bg15ca-kept.png", "image/png", &png(4, 4))
            .await;
        let published = fixture
            .create(
                "image",
                json!({ "file": file.to_string(), "alt": "Described" }),
                None,
            )
            .await
            .expect("create the image");
        assert!(app.state.files().delete(file).await.unwrap());
        assert!(exists(published.id).await, "a published media item stays");

        // So is one someone edited after it was made.
        let file = fixture
            .upload("bg15ca-edited.png", "image/png", &png(4, 4))
            .await;
        fixture
            .create(&post, json!({ "field_image": file.to_string() }), None)
            .await
            .expect("create the second post");
        let edited = assert_one_owner(&fixture, file, "bg15ca-edited.png").await;
        app.state
            .items()
            .update(
                edited,
                set_fields(json!({ "file": file.to_string(), "alt": "Described" })),
                &admin(),
            )
            .await
            .expect("describe the image")
            .expect("the image exists");
        assert!(app.state.files().delete(file).await.unwrap());
        assert!(exists(edited).await, "an edited media item stays");
    });
}

// =============================================================================
// The published image rule (BG15 part 2b)
// =============================================================================

/// The refusal of a published image that has no alternative text and is not
/// marked decorative.
const NO_ALT: &str =
    "Alternative text is required when Decorative is not checked and the item is published.";

/// `host_errors::ERR_ITEM_INVALID_FIELDS`.
const ERR_ITEM_INVALID_FIELDS: i32 = -65;

/// The `(field, code)` of every refusal `err` carries, and its messages; a
/// panic when it is not a field value refusal.
fn refusals(err: &anyhow::Error) -> Vec<(String, String, String)> {
    let invalid = err
        .downcast_ref::<trovato_kernel::content::InvalidFieldValues>()
        .unwrap_or_else(|| panic!("refused as invalid field values: {err:#}"));
    invalid
        .0
        .iter()
        .map(|e| (e.field.clone(), e.code.to_string(), e.message.clone()))
        .collect()
}

fn no_alt() -> Vec<(String, String, String)> {
    vec![(
        "alt".to_string(),
        "required_when".to_string(),
        NO_ALT.to_string(),
    )]
}

impl Fixture {
    /// Create an `image` media item of `file` with `status` and the other
    /// `fields`, through `ItemService`, as the administrator.
    async fn image(&self, file: Uuid, status: i16, mut fields: Value) -> anyhow::Result<Item> {
        fields["file"] = json!(file.to_string());
        let created = self
            .app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "image".to_string(),
                    title: format!("bg15cb {}", suffix()),
                    author_id: Uuid::nil(),
                    status: Some(status),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(fields),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &admin(),
            )
            .await;
        if let Ok(item) = &created {
            self.own_item(item.id);
        }
        created
    }

    /// The number of `image` items holding `file` in their source field.
    async fn images_of(&self, file: Uuid) -> usize {
        media_items_holding(self.app, file).await.len()
    }
}

fn publish() -> UpdateItem {
    UpdateItem {
        status: Some(1),
        fields: None,
        ..set_fields(json!({}))
    }
}

/// The `image` type carries the rule, in the stored form the kernel reads.
#[test]
fn the_image_type_carries_the_published_alt_text_rule() {
    run_test(async {
        let app = shared_app().await;
        let _fixture = Fixture::new(app).await;
        let row = ItemType::find_by_type(&app.db, "image")
            .await
            .unwrap()
            .expect("the image type is installed");
        let rule = json!({ "required_when": { "field": "alt", "when": [
            { "field": "decorative", "equals": "" },
            { "field": "status", "equals": "1" }
        ] } });
        let rules = row.settings["rules"]
            .as_array()
            .unwrap_or_else(|| panic!("the image type has rules: {}", row.settings));
        assert_eq!(rules.iter().filter(|r| **r == rule).count(), 1, "{rules:?}");
    });
}

/// The plugin migration that adds the rule to an `image` type already
/// installed keeps the site's own rules, adds the rule beside a site rule
/// whose list holds its two conditions and more (that rule requires less), and
/// on a second run, the rule now there, writes nothing. Run in a transaction
/// rolled back, so the installed type is left as it was.
#[test]
fn the_alt_text_rule_migration_keeps_a_sites_rules_and_runs_once() {
    const MIGRATION: &str =
        include_str!("../../../plugins/trovato_media/migrations/006_image_alt_text_rule.sql");
    run_test(async {
        let app = shared_app().await;
        let _fixture = Fixture::new(app).await;
        let default = json!({ "required_when": { "field": "alt", "when": [
            { "field": "decorative", "equals": "" },
            { "field": "status", "equals": "1" }
        ] } });
        let own = json!({ "at_least_one": ["alt", "caption"] });
        let narrower = json!({ "required_when": { "field": "alt", "when": [
            { "field": "decorative", "equals": "" },
            { "field": "status", "equals": "1" },
            { "field": "caption", "not_empty": true }
        ] } });

        let mut tx = app.db.begin().await.unwrap();
        sqlx::query(
            "UPDATE item_type SET settings = jsonb_set(settings, '{rules}', $1) \
             WHERE type = 'image' AND plugin = 'trovato_media'",
        )
        .bind(json!([own, narrower]))
        .execute(&mut *tx)
        .await
        .unwrap();

        sqlx::raw_sql(MIGRATION).execute(&mut *tx).await.unwrap();
        assert_eq!(
            image_rules(&mut tx).await,
            json!([own, narrower, default]),
            "the site's rules are kept and the rule is added beside them"
        );
        sqlx::raw_sql(MIGRATION).execute(&mut *tx).await.unwrap();
        assert_eq!(
            image_rules(&mut tx).await,
            json!([own, narrower, default]),
            "a second run writes nothing"
        );
        tx.rollback().await.unwrap();
    });
}

/// Through the item service: a published image without `alt` and with no
/// `decorative` value at all, or with `decorative` false, is refused; the
/// same unpublished saves, and publishing it then is refused; a decorative
/// image saves published without `alt`; and `alt` over 1,024 characters is
/// refused.
#[test]
fn a_published_image_needs_alt_text_or_the_decorative_box() {
    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let file = fixture
            .upload("bg15cb-alt.png", "image/png", &png(4, 4))
            .await;

        // No `decorative` value at all is not decorative.
        let refused = fixture
            .image(file, 1, json!({}))
            .await
            .expect_err("a published image with no alt text and no decorative value");
        assert_eq!(refusals(&refused), no_alt());
        let refused = fixture
            .image(file, 1, json!({ "decorative": false, "alt": "  " }))
            .await
            .expect_err("a published image with blank alt text, not decorative");
        assert_eq!(refusals(&refused), no_alt());
        assert_eq!(fixture.images_of(file).await, 0, "nothing was stored");

        // Unpublished, it saves; publishing it then is refused.
        let draft = fixture
            .image(file, 0, json!({}))
            .await
            .expect("an unpublished image saves without alt text");
        let refused = app
            .state
            .items()
            .update(draft.id, publish(), &admin())
            .await
            .expect_err("publishing an image without alt text");
        assert_eq!(refusals(&refused), no_alt());
        app.state.items().invalidate(draft.id);
        let stored = Item::find_by_id(&app.db, draft.id).await.unwrap().unwrap();
        assert_eq!(stored.status, 0, "the image stayed unpublished");

        // Described, it publishes.
        app.state
            .items()
            .update(
                draft.id,
                UpdateItem {
                    status: Some(1),
                    ..set_fields(json!({ "file": file.to_string(), "alt": "Four pixels" }))
                },
                &admin(),
            )
            .await
            .expect("an image with alt text publishes")
            .expect("the image exists");

        // A decorative image publishes without alt text.
        let other = fixture
            .upload("bg15cb-decorative.png", "image/png", &png(4, 4))
            .await;
        fixture
            .image(other, 1, json!({ "decorative": true }))
            .await
            .expect("a decorative image saves published without alt text");

        // `alt` holds 1,024 characters and no more.
        let long = fixture
            .upload("bg15cb-long.png", "image/png", &png(4, 4))
            .await;
        let refused = fixture
            .image(long, 1, json!({ "alt": "a".repeat(1025) }))
            .await
            .expect_err("alt text over 1,024 characters");
        let codes: Vec<(String, String)> = refusals(&refused)
            .into_iter()
            .map(|(field, code, _)| (field, code))
            .collect();
        assert_eq!(codes, vec![("alt".to_string(), "max_length".to_string())]);
        fixture
            .image(long, 1, json!({ "alt": "a".repeat(1024) }))
            .await
            .expect("alt text of 1,024 characters saves");
    });
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

/// Pull a named input's value out of rendered form HTML.
fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle)?;
    let tag_start = html[..at].rfind('<')?;
    let tag_end = at + html[at..].find('>')?;
    let tag = &html[tag_start..tag_end];
    let value_at = tag.find("value=\"")? + 7;
    let value_end = value_at + tag[value_at..].find('"')?;
    Some(tag[value_at..value_end].to_string())
}

/// GET `path` as the session `cookies`, from `bucket`'s address.
async fn get_as(
    app: &TestApp,
    path: &str,
    cookies: &str,
    bucket: &str,
) -> (axum::http::StatusCode, String) {
    let response = app
        .request_with_cookies(
            axum::http::Request::get(path)
                .header("x-forwarded-for", common::test_ip_for(bucket))
                .body(axum::body::Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// POST JSON to an item route (`/item/add/{type}` or `/item/{id}/edit`), with
/// the CSRF token the matching form page hands out.
async fn json_write(
    app: &TestApp,
    cookies: &str,
    bucket: &str,
    path: &str,
    body: Value,
) -> (axum::http::StatusCode, Value) {
    let (status, html) = get_as(app, path, cookies, bucket).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{html}");
    let csrf = input_value(&html, "_token").expect("csrf token");
    let response = app
        .request_with_cookies(
            axum::http::Request::post(path)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .header("X-CSRF-Token", &csrf)
                .header("x-forwarded-for", common::test_ip_for(bucket))
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let text = body_string(response).await;
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// An administrator's session, removed when the test ends.
async fn admin_session(fixture: &Fixture) -> (Uuid, String, String) {
    let app = fixture.app;
    let name = common::username("bg15cb");
    let cookies = app
        .create_and_login_admin(&name, "bg15cb-password-1", &format!("{name}@test.local"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM tool_invocation WHERE user_id = $1",
            "DELETE FROM user_roles WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    (id, name, cookies)
}

/// The admin item form, the JSON API, MCP (its proposal, when applied) and a
/// plugin's `save-item` each refuse a published image without alt text that
/// is not decorative, with the `required_when` code; the JSON API saves it
/// unpublished and refuses to publish it.
#[test]
fn every_write_path_refuses_a_published_image_without_alt_text() {
    use trovato_kernel::tools::{Channel, Mode, Principal};

    run_test(async {
        let app = shared_app().await;
        let fixture = Fixture::new(app).await;
        let (admin_id, admin_name, cookies) = admin_session(&fixture).await;
        // Every item the administrator makes is the fixture's to remove.
        let made_by_admin = fixture.clone();
        defer_cleanup(move || async move {
            let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1")
                .bind(admin_id)
                .fetch_all(&made_by_admin.app.db)
                .await
                .unwrap_or_default();
            for id in ids {
                made_by_admin.own_item(id);
            }
            made_by_admin.cleanup().await;
        });
        let file = fixture
            .upload("bg15cb-paths.png", "image/png", &png(4, 4))
            .await;

        // The admin item form: the message on the page, nothing stored.
        let add = "/admin/content/add/image";
        let (status, html) = get_as(app, add, &cookies, &admin_name).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{html}");
        let form = format!(
            "_token={}&_form_build_id={}&title=bg15cb+form&file={file}&alt=&_status_rendered=1&status=1",
            urlencoding::encode(&input_value(&html, "_token").unwrap()),
            urlencoding::encode(&input_value(&html, "_form_build_id").unwrap()),
        );
        let response = app
            .request_with_cookies(
                axum::http::Request::post(add)
                    .header(
                        axum::http::header::CONTENT_TYPE,
                        "application/x-www-form-urlencoded",
                    )
                    .header("x-forwarded-for", common::test_ip_for(&admin_name))
                    .body(axum::body::Body::from(form))
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let html = body_string(response).await;
        assert!(!status.is_redirection(), "the form must not save it");
        assert!(html.contains(NO_ALT), "{html}");
        assert_eq!(fixture.images_of(file).await, 0, "the form stored it");

        // The JSON API: 422 with the `required_when` refusal.
        let (status, body) = json_write(
            app,
            &cookies,
            &admin_name,
            "/item/add/image",
            json!({ "title": "bg15cb api", "status": 1, "fields": { "file": file.to_string() } }),
        )
        .await;
        assert_eq!(
            status,
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "{body}"
        );
        let details: Vec<(String, String, String)> = body["details"]
            .as_array()
            .unwrap_or_else(|| panic!("a 422 lists its details: {body}"))
            .iter()
            .map(|d| {
                (
                    d["field"].as_str().unwrap_or_default().to_string(),
                    d["code"].as_str().unwrap_or_default().to_string(),
                    d["message"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        assert_eq!(details, no_alt());
        assert_eq!(fixture.images_of(file).await, 0, "the API stored it");

        // MCP `item_create`, as `tools/call` runs it: a write on the MCP
        // channel is a proposal, and the person who applies it is refused
        // with the code; the proposal stays open.
        let proposed = trovato_kernel::tools::invoke(
            &app.state,
            &Principal::session(admin_id),
            Channel::Mcp,
            "item_create",
            json!({ "content_type": "image", "title": "bg15cb mcp", "status": 1,
                    "fields": { "file": file.to_string() } }),
            Mode::Execute,
        )
        .await
        .map(|out| out.into_value())
        .unwrap_or_else(|e| panic!("an MCP write is proposed: {e:?}"));
        let proposal: Uuid = proposed["proposal_id"]
            .as_str()
            .and_then(|id| id.parse().ok())
            .unwrap_or_else(|| panic!("a proposal receipt: {proposed}"));
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM tool_proposal WHERE id = $1")
                .bind(proposal)
                .execute(&pool)
                .await;
        });
        match trovato_kernel::tools::proposals::apply(&app.state, admin_id, proposal, true).await {
            Err(trovato_kernel::tools::proposals::DecideError::Refused(words)) => {
                assert!(words.contains("/fields/alt"), "{words}");
                assert!(words.contains("(required_when)"), "{words}");
                assert!(words.contains(NO_ALT), "{words}");
            }
            other => panic!("applying the MCP proposal must be refused: {other:?}"),
        }
        assert_eq!(fixture.images_of(file).await, 0, "MCP stored it");

        // A plugin's `save-item`, through `test_item_writer`.
        let (dispatcher, services, _items) = plugin_writer(app);
        let payload = json!({
            "type": "image", "title": "bg15cb plugin", "status": 1,
            "fields": { "file": file.to_string() }, "keep": true
        });
        let result = dispatcher
            .dispatch_to_plugin(
                "tap_queue_worker",
                &payload.to_string(),
                "test_item_writer",
                RequestState::new(admin(), services.clone()),
            )
            .await
            .expect("the fixture ran");
        let out: Value = serde_json::from_str(&result.output).unwrap();
        assert_eq!(out["create"], json!(ERR_ITEM_INVALID_FIELDS), "{out}");
        assert_eq!(fixture.images_of(file).await, 0, "save-item stored it");

        // Unpublished through the JSON API, it saves; publishing it is refused.
        let (status, body) = json_write(
            app,
            &cookies,
            &admin_name,
            "/item/add/image",
            json!({ "title": "bg15cb draft", "status": 0, "fields": { "file": file.to_string() } }),
        )
        .await;
        assert!(status.is_success(), "{status}: {body}");
        let draft = media_items_holding(app, file).await;
        assert_eq!(draft.len(), 1, "the unpublished image was stored");
        fixture.own_item(draft[0]);
        let (status, body) = json_write(
            app,
            &cookies,
            &admin_name,
            &format!("/item/{}/edit", draft[0]),
            json!({ "status": 1 }),
        )
        .await;
        assert_eq!(
            status,
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "{body}"
        );
        app.state.items().invalidate(draft[0]);
        let stored = Item::find_by_id(&app.db, draft[0]).await.unwrap().unwrap();
        assert_eq!(stored.status, 0, "the image stayed unpublished");
    });
}

/// The installed `image` type's rules, read in `tx`.
async fn image_rules(tx: &mut sqlx::PgConnection) -> Value {
    let (rules,): (Value,) = sqlx::query_as(
        "SELECT settings -> 'rules' FROM item_type \
         WHERE type = 'image' AND plugin = 'trovato_media'",
    )
    .fetch_one(tx)
    .await
    .unwrap();
    rules
}
