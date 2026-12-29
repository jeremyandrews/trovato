// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
// Each target that uses this module uses a part of it.
#![allow(dead_code)]
//! The two sites the tests of served files ask, one where no plugin votes on
//! item access and one where `trovato_blog` does, and what those tests make on
//! them: files, pages, groups and the people who ask. Each target has a scratch
//! database for each site, dropped when the process exits.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use trovato_kernel::group::{GroupContentType, GroupRole, GroupType, GroupVisibility, RoleScope};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateItemType, Item, ItemType, UpdateItem};
use trovato_kernel::tap::UserContext;
use trovato_kernel::telemetry::RequestProfileSnapshot;
use uuid::Uuid;

use super::common::{self, TestApp, defer_cleanup};

/// The page type: a `File` field, a reference to an old media item, and text.
pub const PAGE: &str = "bg15ga_page";

/// The same, held by a private group type.
pub const POST: &str = "bg15ga_post";

/// A media type shaped as the `media` type of earlier releases: its items name
/// their file in `field_file`, and two of them may name one file.
pub const OLD_MEDIA: &str = "bg15ga_old_media";

/// The private group type.
pub const GROUP: &str = "bg15ga_group";

/// A site where no plugin votes on item access.
pub fn plain_site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    site(&SITE, None)
}

/// A site where `trovato_blog` answers `tap_item_access`, as a stock one.
pub fn voting_site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    site(&SITE, Some("trovato_blog"))
}

pub fn site(cell: &'static OnceLock<TestApp>, voter: Option<&'static str>) -> &'static TestApp {
    // Statements are counted by the query listener, as in production. The
    // binary's one global subscriber: a scoped one can miss the first
    // statement of a callsite whose interest was cached before it existed.
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        use tracing_subscriber::Layer;
        use tracing_subscriber::filter::dynamic_filter_fn;
        use tracing_subscriber::layer::SubscriberExt;
        let capturing = dynamic_filter_fn(|meta, _| {
            meta.target() == "sqlx::query" && STATEMENTS_OF.try_with(|_| ()).is_ok()
        });
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener())
                .with(KeepStatements.with_filter(capturing)),
        )
        .expect("the only subscriber in this binary");
    });
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_site(voter)))
            .join()
            .expect("the site was not built")
    })
}

async fn build_site(voter: Option<&str>) -> TestApp {
    let db = common::migrated_db::migrated_scratch_db("mediaserve").await;
    for plugin in ["trovato_image_styles", "trovato_media"]
        .into_iter()
        .chain(voter)
    {
        trovato_kernel::plugin::status::install_plugin(db.pool(), plugin, "1.0.0")
            .await
            .unwrap_or_else(|e| panic!("install {plugin}: {e:#}"));
    }
    let database_url = db.url();
    db.keep_until_exit().await;
    // The voter alone: loading every plugin would be the slowest part.
    let plugins = voter.map(|name| common::plugin_copy::copy_with_manifest(name, str::to_string));
    let dirs = plugins.iter().cloned().collect();
    let app = TestApp::with_config(|config| {
        config.database_url = database_url;
        config.plugins_dirs = dirs;
        common::without_jit(config);
    })
    .await;
    if let Some(copy) = plugins {
        let _ = std::fs::remove_dir_all(copy);
    }
    assert!(app.state.image_styles().is_some());
    assert_eq!(
        app.state
            .tap_dispatcher()
            .registry()
            .has_tap("tap_item_access"),
        voter == Some("trovato_blog"),
        "whether a plugin votes on item access"
    );
    common::ensure_plugin_tables(&app, "trovato_media");
    app.state.content_types().reload_from_db().await.unwrap();

    let media_field = json!({ "field_name": "field_media", "label": "Media",
                              "field_type": { "RecordReference": OLD_MEDIA } });
    let file_field = json!({ "field_name": "field_image", "label": "Image", "field_type": "File",
                             "cardinality": -1, "settings": { "translatable": true } });
    let body = json!({ "field_name": "field_body", "label": "Body", "field_type": "TextLong" });
    let old_file = json!({ "field_name": "field_file", "label": "File", "field_type": "File" });
    for (name, kind, settings) in [
        (
            PAGE,
            "content",
            json!({ "fields": [file_field, media_field, body] }),
        ),
        (
            POST,
            "content",
            json!({ "fields": [file_field, media_field, body] }),
        ),
        (
            OLD_MEDIA,
            "media",
            json!({ "fields": [old_file],
                    "media": { "source": "image", "source_field": "field_file" } }),
        ),
    ] {
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: name.to_string(),
                label: name.to_string(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(settings),
                kind: kind.to_string(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("create {name}: {e:#}"));
    }
    app.state.content_types().reload_from_db().await.unwrap();

    let mut group = GroupType::new(GROUP, "Private", GroupVisibility::Private);
    group.content_types = vec![GroupContentType {
        item_type: POST.to_string(),
        cardinality: 1,
    }];
    let reads = vec!["view group".to_string(), "view content".to_string()];
    group.roles = vec![
        GroupRole {
            name: "visitor".into(),
            label: "visitor".into(),
            scope: RoleScope::Outsider,
            site_roles: vec!["anonymous".into(), "authenticated".into()],
            admin: false,
            permissions: reads.clone(),
        },
        GroupRole {
            name: "member".into(),
            label: "member".into(),
            scope: RoleScope::Insider,
            site_roles: vec!["authenticated".into()],
            admin: false,
            permissions: reads,
        },
    ];
    app.state
        .groups()
        .save_type(&group)
        .await
        .expect("save the group type");
    app
}

tokio::task_local! {
    /// Where [`statements_of`] keeps what its future runs.
    static STATEMENTS_OF: Arc<Mutex<Vec<String>>>;
}

/// Keeps the text of every statement of a [`statements_of`] future.
struct KeepStatements;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for KeepStatements {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Text(String, String);
        impl tracing::field::Visit for Text {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                match field.name() {
                    "summary" => self.0 = value.to_string(),
                    "db.statement" => self.1 = value.trim().to_string(),
                    _ => {}
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        let mut text = Text::default();
        event.record(&mut text);
        let _ = STATEMENTS_OF.try_with(|kept| {
            kept.lock()
                .unwrap()
                .push(if text.1.is_empty() { text.0 } else { text.1 });
        });
    }
}

/// What `run` answers, and the text of every statement it ran.
pub async fn statements_of<F: Future>(run: F) -> (F::Output, Vec<String>) {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let out = STATEMENTS_OF.scope(kept.clone(), run).await;
    let kept = kept.lock().unwrap().clone();
    (out, kept)
}

pub fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// An uploaded file: its id and its path after `/files/`.
#[derive(Clone, Debug)]
pub struct Uploaded {
    pub id: Uuid,
    pub path: String,
}

impl Uploaded {
    pub fn url(&self) -> String {
        format!("/files/{}", self.path)
    }

    pub fn derivative(&self) -> String {
        format!("/files/styles/w400/{}", self.path)
    }
}

/// Upload an image as `owner`; its bytes, and those of every derivative a
/// request made of it, go when the test ends.
pub async fn upload(app: &TestApp, owner: Uuid) -> Uploaded {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([200, 30, 30])))
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encode a PNG");
    let up = app
        .state
        .files()
        .upload(
            owner,
            &format!("bg15ga-{}.png", Uuid::now_v7().simple()),
            "image/png",
            &png.into_inner(),
        )
        .await
        .expect("upload");
    let path = up.uri.strip_prefix("local://").unwrap().to_string();
    let (files, id, original) = (app.state.files().clone(), up.id, path.clone());
    defer_cleanup(move || async move {
        let _ = files.delete(id).await;
        for style in files.storage().stored_styles().await.unwrap_or_default() {
            let copy = trovato_kernel::services::image_style::derivative_uri(&style, &original);
            let _ = files.storage().delete(&copy).await;
        }
    });
    Uploaded { id, path }
}

/// Create an item through `ItemService`, as every form does.
pub async fn create(
    app: &TestApp,
    item_type: &str,
    author: Uuid,
    published: bool,
    stage: Uuid,
    fields: Value,
) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: format!("bg15ga {}", Uuid::now_v7().simple()),
                author_id: author,
                status: Some(i16::from(published)),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(stage),
                language: None,
                log: None,
            },
            &admin(),
        )
        .await
        .unwrap_or_else(|e| panic!("create a {item_type}: {e:#}"))
        .id
}

/// A `File` value naming `file`.
pub fn shows(file: &Uploaded) -> Value {
    json!({ "field_image": [file.id.to_string()] })
}

/// A value naming the media item `media`.
pub fn shows_media(media: Uuid) -> Value {
    json!({ "field_media": media.to_string() })
}

/// Text holding `file` by its address.
pub fn embeds(file: &Uploaded) -> Value {
    json!({ "field_body": format!("Look: {}", file.url()) })
}

/// An old media item of `author` showing `file`, as the files move left it:
/// the file's owner when it had none.
pub async fn old_media(app: &TestApp, author: Uuid, file: &Uploaded) -> Uuid {
    let item = Item::create(
        &app.db,
        CreateItem {
            item_type: OLD_MEDIA.to_string(),
            title: format!("bg15ga {}", Uuid::now_v7().simple()),
            author_id: author,
            status: Some(1),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(json!({ "field_file": file.id.to_string() })),
            stage_id: Some(LIVE_STAGE_ID),
            language: None,
            log: None,
        },
    )
    .await
    .expect("create an old media item")
    .id;
    sqlx::query(
        "UPDATE file_managed SET media_id = COALESCE(media_id, $1), status = 1 WHERE id = $2",
    )
    .bind(item)
    .bind(file.id)
    .execute(&app.db)
    .await
    .unwrap();
    let owner = owner_of(app, file).await.unwrap();
    if owner != item {
        // What `trovato references rebuild` writes for the second item.
        sqlx::query(
            "INSERT INTO item_reference \
             (target_id, source_id, field, stage_id, source_live_published, tenant_id) \
             SELECT $1, id, 'field_file', stage_id, true, tenant_id FROM item WHERE id = $2 \
             ON CONFLICT DO NOTHING",
        )
        .bind(owner)
        .bind(item)
        .execute(&app.db)
        .await
        .unwrap();
    }
    item
}

/// The media item owning `file`.
pub async fn owner_of(app: &TestApp, file: &Uploaded) -> Option<Uuid> {
    sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
        .bind(file.id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Put `item` in a new private group and return the group.
pub async fn in_private_group(app: &TestApp, item: Uuid) -> Uuid {
    let group = app
        .state
        .groups()
        .create_group(GROUP, "bg15ga club", 1, &admin())
        .await
        .expect("create a group")
        .id;
    app.state
        .groups()
        .add_content(group, item)
        .await
        .expect("add the item to the group");
    group
}

/// The count kept of the public uses of the media item owning `file`.
pub async fn public_uses(app: &TestApp, file: &Uploaded) -> i64 {
    let media = owner_of(app, file).await.expect("a media item owns it");
    sqlx::query_scalar(
        "SELECT COALESCE((SELECT value FROM item_aggregate \
         WHERE name = 'media_public_uses' AND key = $1 AND scope = 'all'), 0)",
    )
    .bind(media.to_string())
    .fetch_one(&app.db)
    .await
    .unwrap()
}

/// Who asks. An account holds what every signed in account holds, and:
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Viewer {
    /// Nobody signed in.
    Anonymous,
    /// Nothing more.
    Reader,
    /// Uploaded every file, so its media items are theirs.
    Uploader,
    /// Wrote the pages, and may view their own unpublished content.
    Author,
    /// May view and edit any content.
    Editor,
    /// Is in the private group.
    Member,
    /// May use stages and view any page.
    Stager,
    /// Holds `access files`.
    Filer,
    /// Holds `access media overview`.
    Overview,
}

pub const VIEWERS: [Viewer; 9] = [
    Viewer::Anonymous,
    Viewer::Reader,
    Viewer::Uploader,
    Viewer::Author,
    Viewer::Editor,
    Viewer::Member,
    Viewer::Stager,
    Viewer::Filer,
    Viewer::Overview,
];

/// Everyone in [`VIEWERS`], with the cookies each asks with.
pub async fn people(app: &TestApp) -> BTreeMap<Viewer, (Uuid, String)> {
    let view_pages = format!("view any {PAGE}");
    let mut people = BTreeMap::new();
    for viewer in VIEWERS {
        let permissions: &[&str] = match viewer {
            Viewer::Anonymous => {
                people.insert(viewer, (Uuid::nil(), String::new()));
                continue;
            }
            Viewer::Reader | Viewer::Uploader | Viewer::Member => &[],
            Viewer::Author => &["view own unpublished content"],
            Viewer::Editor => &["view any content", "edit any content"],
            Viewer::Stager => &["use stages", &view_pages],
            Viewer::Filer => &["access files"],
            Viewer::Overview => &["access media overview"],
        };
        people.insert(
            viewer,
            common::user_holding(app, "bg15ga", permissions).await,
        );
    }
    people
}

pub fn no_change() -> UpdateItem {
    UpdateItem {
        title: None,
        status: None,
        promote: None,
        sticky: None,
        fields: None,
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    }
}

/// Ask for `url`: the status, `Cache-Control` and statements of the answer.
pub async fn ask(app: &TestApp, url: &str, cookies: &str) -> (StatusCode, String, u32) {
    let response = app
        .request_with_cookies(Request::get(url).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let cache = response
        .headers()
        .get(header::CACHE_CONTROL)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let queries = response
        .extensions()
        .get::<RequestProfileSnapshot>()
        .expect("the timing layer leaves a profile in every response")
        .queries;
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(
        status != StatusCode::OK || !bytes.is_empty(),
        "{url}: no bytes"
    );
    (status, cache, queries)
}

/// The viewer an anonymous visitor is.
pub async fn visitor(app: &TestApp) -> UserContext {
    let mut visitor = UserContext::anonymous();
    visitor.permissions = sqlx::query_scalar(
        "SELECT p.permission FROM role_permissions p JOIN roles r ON r.id = p.role_id \
         WHERE r.name = 'anonymous user' OR r.name = 'anonymous'",
    )
    .fetch_all(&app.db)
    .await
    .unwrap();
    if !visitor.can("access content") {
        visitor.permissions.push("access content".to_string());
    }
    visitor
}

pub fn signed_in(id: Uuid, extra: &[&str]) -> UserContext {
    let mut permissions = vec!["access content".to_string()];
    permissions.extend(extra.iter().map(|p| p.to_string()));
    UserContext::authenticated(id, permissions)
}

/// An account of its own.
pub async fn account(app: &TestApp) -> Uuid {
    let name = common::username("bg15ga");
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    common::user_id_of(app, &name).await
}

/// Whether `viewer` is served `file`.
pub async fn served(app: &TestApp, file: &Uploaded, viewer: &UserContext) -> bool {
    app.state
        .items()
        .can_serve_file(&format!("local://{}", file.path), viewer)
        .await
        .expect("decide the file")
}

/// What a visitor is answered for `file` over HTTP.
pub async fn visited(app: &TestApp, file: &Uploaded) -> StatusCode {
    ask(app, &file.url(), "").await.0
}

/// Publish or unpublish `item` through `ItemService`, as its form does.
pub async fn publish(app: &TestApp, item: Uuid, published: bool) {
    app.state
        .items()
        .update(
            item,
            UpdateItem {
                status: Some(i16::from(published)),
                ..no_change()
            },
            &admin(),
        )
        .await
        .expect("save the status")
        .expect("the item");
}
