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
            .create("image", json!({ "file": broken.to_string() }), None)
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
            .update(id, set_fields(fields), &admin())
            .await
            .expect("save the item again")
            .expect("the item exists");
        assert_eq!(
            assert_one_owner(&fixture, file, "bg15ca-plugin.png").await,
            owner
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
            .create("image", json!({ "file": file.to_string() }), Some(stage))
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
                json!({ "file": file.to_string() }),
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
