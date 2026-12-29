// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Files are served by the rule of the media item they belong to (BG15 part
//! 6a).
//!
//! [`TABLE`] is the record: for each file and viewer, the status and
//! `Cache-Control` the kernel answered before the change, taken from it by
//! this test's first commit, and the statements of a request. Those are the
//! answers after the change too, except the cells named [`OPENED`], [`WRONG`],
//! [`LOST`] and [`SHUT`], each of which says what the answer was and why it is
//! another now.
//!
//! The table is asked of two sites: one where no plugin votes on item access,
//! so the statement decides alone, and one where `trovato_blog` votes, as on
//! every stock site.
//!
//! Every test runs on a scratch database, dropped when the process exits; the
//! stored files are removed by the test that made them.
//!
//! Requires Postgres and Redis, and the built plugins.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::group::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateItemType, Item, ItemType, UpdateItem};
use trovato_kernel::tap::UserContext;
use trovato_kernel::telemetry::RequestProfileSnapshot;
use uuid::Uuid;

/// The page type: a `File` field, a reference to an old media item, and text.
const PAGE: &str = "bg15ga_page";
/// The same, held by a private group type.
const POST: &str = "bg15ga_post";
/// A media type shaped as the `media` type of earlier releases: its items name
/// their file in `field_file`, and two of them may name one file.
const OLD_MEDIA: &str = "bg15ga_old_media";
/// The private group type.
const GROUP: &str = "bg15ga_group";

// =============================================================================
// The sites
// =============================================================================

/// A site where no plugin votes on item access.
fn plain_site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    site(&SITE, None)
}

/// A site where `trovato_blog` answers `tap_item_access`, as a stock one.
fn voting_site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    site(&SITE, Some("trovato_blog"))
}

fn site(cell: &'static OnceLock<TestApp>, voter: Option<&'static str>) -> &'static TestApp {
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
async fn statements_of<F: Future>(run: F) -> (F::Output, Vec<String>) {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let out = STATEMENTS_OF.scope(kept.clone(), run).await;
    let kept = kept.lock().unwrap().clone();
    (out, kept)
}

// =============================================================================
// What a test makes
// =============================================================================

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// An uploaded file: its id and its path after `/files/`.
#[derive(Clone, Debug)]
struct Uploaded {
    id: Uuid,
    path: String,
}

impl Uploaded {
    fn url(&self) -> String {
        format!("/files/{}", self.path)
    }

    fn derivative(&self) -> String {
        format!("/files/styles/w400/{}", self.path)
    }
}

/// Upload an image as `owner`; its bytes, and those of every derivative a
/// request made of it, go when the test ends.
async fn upload(app: &TestApp, owner: Uuid) -> Uploaded {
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
async fn create(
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
fn shows(file: &Uploaded) -> Value {
    json!({ "field_image": [file.id.to_string()] })
}

/// A value naming the media item `media`.
fn shows_media(media: Uuid) -> Value {
    json!({ "field_media": media.to_string() })
}

/// Text holding `file` by its address.
fn embeds(file: &Uploaded) -> Value {
    json!({ "field_body": format!("Look: {}", file.url()) })
}

/// An old media item of `author` showing `file`, as the files move left it:
/// the file's owner when it had none.
async fn old_media(app: &TestApp, author: Uuid, file: &Uploaded) -> Uuid {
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
async fn owner_of(app: &TestApp, file: &Uploaded) -> Option<Uuid> {
    sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
        .bind(file.id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Put `item` in a new private group and return the group.
async fn in_private_group(app: &TestApp, item: Uuid) -> Uuid {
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
async fn public_uses(app: &TestApp, file: &Uploaded) -> i64 {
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

// =============================================================================
// The table
// =============================================================================

/// Who asks. An account holds what every signed in account holds, and:
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Viewer {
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

const VIEWERS: [Viewer; 9] = [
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

/// One answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    /// 200, and any cache may keep it.
    Public,
    /// 200, and no cache may.
    Private,
    /// 404.
    Hidden,
}

use Seen::{Hidden as N, Private as S, Public as P};

/// 404 before, and right for the rule that was: the media item's author, and
/// those who see every media item of the site, now open its file whoever uses
/// it, as the media view rule says.
const OPENED: Seen = Seen::Private;
/// 404 before, wrongly: the uploader of a file no content uses.
const WRONG: Seen = Seen::Private;
/// 404 before, wrongly: the page's use of the media item, by its
/// id, was not read.
const LOST: Seen = Seen::Public;
/// As [`LOST`], for a viewer whose permission opened the file even so.
const SHUT: Seen = Seen::Public;

/// `(file, answer for each of VIEWERS)`.
#[rustfmt::skip]
const TABLE: [(&str, [Seen; 9]); 13] = [
    // file                             anon rdr  upl     auth edit memb stag file over
    ("on a published page",            [P,   P,   P,      P,   P,   P,   P,   P,   P]),
    ("on a draft",                     [N,   N,   OPENED, S,   S,   N,   S,   S,   OPENED]),
    ("on a private group's post",      [N,   N,   OPENED, N,   N,   S,   N,   S,   OPENED]),
    ("on a group's and a public post", [P,   P,   P,      P,   P,   P,   P,   P,   P]),
    ("on an internal stage",           [N,   N,   OPENED, N,   S,   N,   S,   S,   OPENED]),
    ("in no item, uploaded",           [N,   N,   S,      N,   N,   N,   N,   S,   N]),
    ("in a published page's text",     [P,   P,   P,      P,   P,   P,   P,   P,   P]),
    ("in a draft's text",              [N,   N,   OPENED, S,   S,   N,   S,   S,   OPENED]),
    ("of an old media item on a page", [P,   P,   P,      P,   P,   P,   P,   P,   P]),
    ("of an old media item nothing uses",
                                       [N,   N,   WRONG,  N,   N,   N,   N,   S,   OPENED]),
    ("of an old media item, page saved",
                                       [LOST, LOST, LOST,   LOST,LOST,LOST,LOST,SHUT,LOST]),
    ("of an old media item, new page",
                                       [LOST, LOST, LOST,   LOST,LOST,LOST,LOST,SHUT,LOST]),
    ("in a group post's text",         [N,   N,   OPENED, N,   N,   S,   N,   S,   OPENED]),
];

/// The statements of one request for the file (its image derivative takes the
/// same), once the caches a visit fills are warm: the file, then `(anonymous,
/// reader)`, as recorded before the change but for a group's post.
/// A signed in viewer's answer is checked again for an anonymous visitor, to
/// say whether a shared cache may keep it.
///
/// A group's post took one statement more for each viewer asked about, (4, 5)
/// and (4, 8): the viewer's standing in the group was read by a statement of its own, and is
/// read inside the one that decides now.
///
/// A file a public page uses took (3, 6) until its media item's public uses
/// were counted (BG15 part 6b): the statement that reads the file reads the
/// count, and no other decides.
const STATEMENTS: [(&str, (u32, u32)); 6] = [
    ("on a published page", (2, 4)),
    ("on a draft", (3, 4)),
    ("on a private group's post", (3, 4)),
    ("on a group's and a public post", (2, 4)),
    ("in no item, uploaded", (2, 3)),
    ("in a published page's text", (2, 4)),
];

/// Everyone in [`VIEWERS`], with the cookies each asks with.
async fn people(app: &TestApp) -> BTreeMap<Viewer, (Uuid, String)> {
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

/// Every file of [`TABLE`], by its name there.
async fn files(
    app: &TestApp,
    people: &BTreeMap<Viewer, (Uuid, String)>,
) -> BTreeMap<&'static str, Uploaded> {
    let uploader = people[&Viewer::Uploader].0;
    let author = people[&Viewer::Author].0;
    let live = LIVE_STAGE_ID;
    let mut files = BTreeMap::new();

    let file = upload(app, uploader).await;
    create(app, PAGE, author, true, live, shows(&file)).await;
    files.insert("on a published page", file);

    let file = upload(app, uploader).await;
    create(app, PAGE, author, false, live, shows(&file)).await;
    files.insert("on a draft", file);

    let file = upload(app, uploader).await;
    let post = create(app, POST, Uuid::nil(), true, live, shows(&file)).await;
    let group = in_private_group(app, post).await;
    app.state
        .groups()
        .add_member(group, people[&Viewer::Member].0, MemberState::Active)
        .await
        .expect("a member");
    files.insert("on a private group's post", file);

    let file = upload(app, uploader).await;
    let post = create(app, POST, Uuid::nil(), true, live, shows(&file)).await;
    app.state.groups().add_content(group, post).await.unwrap();
    create(app, POST, Uuid::nil(), true, live, shows(&file)).await;
    files.insert("on a group's and a public post", file);

    let stage = common::create_test_stage(app, "bg15ga").await;
    let file = upload(app, uploader).await;
    create(app, PAGE, Uuid::nil(), true, stage, shows(&file)).await;
    files.insert("on an internal stage", file);

    files.insert("in no item, uploaded", upload(app, uploader).await);

    // Placed by its address: kept, and given its media item by the save.
    let file = upload(app, uploader).await;
    create(app, PAGE, author, true, live, embeds(&file)).await;
    assert!(owner_of(app, &file).await.is_some(), "text gives an owner");
    let status: i16 = sqlx::query_scalar("SELECT status FROM file_managed WHERE id = $1")
        .bind(file.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(status, 1, "and keeps the file");
    files.insert("in a published page's text", file);

    let file = upload(app, uploader).await;
    create(app, PAGE, author, false, live, embeds(&file)).await;
    files.insert("in a draft's text", file);

    let file = upload(app, uploader).await;
    let post = create(app, POST, Uuid::nil(), true, live, embeds(&file)).await;
    app.state.groups().add_content(group, post).await.unwrap();
    files.insert("in a group post's text", file);

    // An upgraded site: the page names the media item, not its file.
    let file = upload(app, uploader).await;
    let media = old_media(app, uploader, &file).await;
    create(app, PAGE, author, true, live, shows_media(media)).await;
    files.insert("of an old media item on a page", file);

    let file = upload(app, uploader).await;
    old_media(app, uploader, &file).await;
    files.insert("of an old media item nothing uses", file);

    let file = upload(app, uploader).await;
    let media = old_media(app, uploader, &file).await;
    let page = create(app, PAGE, author, true, live, shows_media(media)).await;
    save(app, page, shows_media(media)).await;
    files.insert("of an old media item, page saved", file);

    let file = upload(app, uploader).await;
    let media = old_media(app, uploader, &file).await;
    create(app, PAGE, author, true, live, shows_media(media)).await;
    files.insert("of an old media item, new page", file);

    files
}

/// Save new field values of `item` through `ItemService`, as its form does.
async fn save(app: &TestApp, item: Uuid, fields: Value) {
    app.state
        .items()
        .update(
            item,
            UpdateItem {
                fields: Some(fields),
                ..no_change()
            },
            &admin(),
        )
        .await
        .expect("save the item")
        .expect("the item");
}

fn no_change() -> UpdateItem {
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
async fn ask(app: &TestApp, url: &str, cookies: &str) -> (StatusCode, String, u32) {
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

/// What an answer was, or what else came.
fn seen(status: StatusCode, cache: &str, public: &str) -> Result<Seen, String> {
    match (status, cache) {
        (StatusCode::OK, c) if c == public => Ok(Seen::Public),
        (StatusCode::OK, "private, no-store") => Ok(Seen::Private),
        (StatusCode::NOT_FOUND, _) => Ok(Seen::Hidden),
        other => Err(format!("{other:?}")),
    }
}

const FILE_CACHE: &str = "public, max-age=604800";
const DERIVATIVE_CACHE: &str = "public, max-age=86400";

async fn the_table_holds(app: &'static TestApp) {
    let people = people(app).await;
    let files = files(app, &people).await;
    let mut wrong = Vec::new();
    for (name, answers) in TABLE {
        let file = &files[name];
        for (url, public) in [
            (file.url(), FILE_CACHE),
            (file.derivative(), DERIVATIVE_CACHE),
        ] {
            // Every viewer at once: each answer stands alone.
            let mut asked = tokio::task::JoinSet::new();
            for (viewer, answer) in VIEWERS.into_iter().zip(answers) {
                let (url, cookies) = (url.clone(), people[&viewer].1.clone());
                let ask = async move {
                    let (status, cache, _) = ask(app, &url, &cookies).await;
                    let got = seen(status, &cache, public);
                    (got != Ok(answer)).then(|| {
                        format!("{name}, {viewer:?}: {got:?}, expected {answer:?} ({url})")
                    })
                };
                asked.spawn(ask);
            }
            wrong.extend(asked.join_all().await.into_iter().flatten());
        }
    }
    for (name, (anonymous, reader)) in STATEMENTS {
        for (viewer, expected) in [(Viewer::Anonymous, anonymous), (Viewer::Reader, reader)] {
            for url in [files[name].url(), files[name].derivative()] {
                // The fewest of a few: another process on the same Redis may
                // empty the caches between two requests.
                let mut fewest = u32::MAX;
                for _ in 0..6 {
                    fewest = fewest.min(ask(app, &url, &people[&viewer].1).await.2);
                    if fewest <= expected {
                        break;
                    }
                }
                if fewest != expected {
                    wrong.push(format!(
                        "{name}, {viewer:?}: {fewest} statements, expected {expected} ({url})"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Every file answers every viewer as recorded, at the recorded statements,
/// where no plugin votes on item access.
#[test]
fn every_file_answers_every_viewer_as_recorded() {
    run_test(async { the_table_holds(plain_site()).await });
}

/// The same where a plugin does.
#[test]
fn every_file_answers_as_recorded_where_a_plugin_votes() {
    run_test(async { the_table_holds(voting_site()).await });
}

// =============================================================================
// What the files move left at risk, and what the media rule adds
// =============================================================================

/// The viewer an anonymous visitor is.
async fn visitor(app: &TestApp) -> UserContext {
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

fn signed_in(id: Uuid, extra: &[&str]) -> UserContext {
    let mut permissions = vec!["access content".to_string()];
    permissions.extend(extra.iter().map(|p| p.to_string()));
    UserContext::authenticated(id, permissions)
}

/// An account of its own.
async fn account(app: &TestApp) -> Uuid {
    let name = common::username("bg15ga");
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    common::user_id_of(app, &name).await
}

/// Whether `viewer` is served `file`.
async fn served(app: &TestApp, file: &Uploaded, viewer: &UserContext) -> bool {
    app.state
        .items()
        .can_serve_file(&format!("local://{}", file.path), viewer)
        .await
        .expect("decide the file")
}

/// What a visitor is answered for `file` over HTTP.
async fn visited(app: &TestApp, file: &Uploaded) -> StatusCode {
    ask(app, &file.url(), "").await.0
}

/// A published page showing an old media item by reference still shows its
/// picture to a visitor after the page is saved.
#[test]
fn a_saved_page_still_shows_the_file_of_an_old_media_item() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        let media = old_media(app, uploader, &file).await;
        let page = create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows_media(media)).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK, "as upgraded");
        save(app, page, shows_media(media)).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK, "after the save");
    });
}

/// A page made after the upgrade shows it too.
#[test]
fn a_new_page_shows_the_file_of_an_old_media_item() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        let media = old_media(app, uploader, &file).await;
        create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows_media(media)).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK);
    });
}

/// A published page that names an old media item no reader of the page could
/// open when it was content, a draft or one in a private group, shows a visitor
/// no picture, however the page spells the name. The same file attached to a
/// page is shown.
#[test]
fn a_page_naming_a_hidden_old_media_item_does_not_open_its_file() {
    run_test(async {
        for app in [plain_site(), voting_site()] {
            let uploader = account(app).await;
            for grouped in [false, true] {
                let file = upload(app, uploader).await;
                let media = old_media(app, uploader, &file).await;
                if grouped {
                    let post = create(app, POST, uploader, true, LIVE_STAGE_ID, json!({})).await;
                    let group = in_private_group(app, post).await;
                    // As from before the upgrade: the group type holds posts.
                    sqlx::query(
                        "INSERT INTO group_relationship \
                         (id, group_id, kind, target_type, target_id, created) \
                         VALUES (gen_random_uuid(), $1, 'content', 'item', $2, 1)",
                    )
                    .bind(group)
                    .bind(media)
                    .execute(&app.db)
                    .await
                    .unwrap();
                } else {
                    sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
                        .bind(media)
                        .execute(&app.db)
                        .await
                        .unwrap();
                }
                for named in [
                    json!(media.to_string()),
                    json!({ "target_id": format!(" {{{}}} ", media.simple()).to_uppercase() }),
                    json!([{ "value": { "target_id": media.to_string() } }]),
                ] {
                    let fields = json!({ "field_media": named });
                    let page = create(app, PAGE, uploader, true, LIVE_STAGE_ID, json!({})).await;
                    set_fields(app, page, fields.clone()).await;
                    sqlx::query(
                        "INSERT INTO item_reference \
                         (target_id, source_id, field, stage_id, source_live_published, tenant_id) \
                         SELECT $1, id, 'field_media', stage_id, true, tenant_id FROM item \
                         WHERE id = $2",
                    )
                    .bind(media)
                    .bind(page)
                    .execute(&app.db)
                    .await
                    .unwrap();
                    assert_eq!(
                        visited(app, &file).await,
                        StatusCode::NOT_FOUND,
                        "grouped: {grouped}, {fields}"
                    );
                }
                create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows(&file)).await;
                assert_eq!(visited(app, &file).await, StatusCode::OK, "attached");
            }
        }
    });
}

/// Two old media items show one file and only one owns it. A page using the
/// other shows the picture, and a page using neither opens nothing.
#[test]
fn a_file_is_served_through_an_old_media_item_that_does_not_own_it() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        let owner = old_media(app, uploader, &file).await;
        let other = old_media(app, Uuid::nil(), &file).await;
        assert_eq!(owner_of(app, &file).await, Some(owner));
        assert_eq!(
            visited(app, &file).await,
            StatusCode::NOT_FOUND,
            "used by no page"
        );
        create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows_media(other)).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK);
        // However the older media item spells its file's id.
        for spelled in [
            json!(format!(" {} ", file.id.to_string().to_uppercase())),
            json!([format!("{{{}}}", file.id)]),
            json!(file.id.simple().to_string()),
            json!(file.id.urn().to_string()),
        ] {
            set_fields(app, other, json!({ "field_file": spelled })).await;
            assert_eq!(visited(app, &file).await, StatusCode::OK, "{spelled}");
        }
        set_fields(
            app,
            other,
            json!({ "field_file": Uuid::now_v7().to_string() }),
        )
        .await;
        assert_eq!(
            visited(app, &file).await,
            StatusCode::NOT_FOUND,
            "another file"
        );
    });
}

/// Store `fields` as the values of `item`, with no write rule run, as a row
/// from before the rules is.
async fn set_fields(app: &TestApp, item: Uuid, fields: Value) {
    sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
        .bind(item)
        .bind(fields)
        .execute(&app.db)
        .await
        .unwrap();
}

/// Who uploaded the file of an old media item nothing uses may open it,
/// whoever the media item's author is; a stranger may not.
#[test]
fn the_uploader_may_open_the_file_of_an_unused_old_media_item() {
    run_test(async {
        let app = plain_site();
        let (uploader, other) = (account(app).await, account(app).await);
        let file = upload(app, uploader).await;
        old_media(app, other, &file).await;
        assert!(
            served(app, &file, &signed_in(uploader, &[])).await,
            "the uploader"
        );
        assert!(
            served(app, &file, &signed_in(other, &[])).await,
            "the author"
        );
        assert!(!served(app, &file, &signed_in(account(app).await, &[])).await);
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
    });
}

/// A media item given a new file keeps the earlier one, and both are served
/// by the media item's rule.
#[test]
fn the_file_of_an_earlier_revision_is_served_by_the_same_rule() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let (first, second) = (upload(app, uploader).await, upload(app, uploader).await);
        let media = create(
            app,
            "image",
            uploader,
            false,
            LIVE_STAGE_ID,
            json!({ "file": first.id.to_string(), "alt": "One" }),
        )
        .await;
        save(
            app,
            media,
            json!({ "file": second.id.to_string(), "alt": "Two" }),
        )
        .await;
        for file in [&first, &second] {
            assert_eq!(owner_of(app, file).await, Some(media));
            assert_eq!(visited(app, file).await, StatusCode::NOT_FOUND);
        }
        create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows(&second)).await;
        assert_eq!(
            visited(app, &second).await,
            StatusCode::OK,
            "the current file"
        );
        assert_eq!(
            visited(app, &first).await,
            StatusCode::OK,
            "the earlier file"
        );
    });
}

/// A media item a private group's post uses first and a public post second is
/// served to a visitor: the first use does not decide.
#[test]
fn a_public_use_after_a_private_one_opens_the_file() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        let media = old_media(app, uploader, &file).await;
        let live = LIVE_STAGE_ID;
        let first = create(app, POST, Uuid::nil(), true, live, shows_media(media)).await;
        in_private_group(app, first).await;
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
        create(app, POST, Uuid::nil(), true, live, shows_media(media)).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK);
    });
}

/// Once an item takes a file by a `File` value, the file belongs to a media
/// item. A page holding it in text by its address goes on showing it.
#[test]
fn a_page_embedding_a_file_keeps_it_when_the_file_gets_an_owner() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        create(app, PAGE, uploader, true, LIVE_STAGE_ID, embeds(&file)).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK);
        create(app, PAGE, uploader, false, LIVE_STAGE_ID, shows(&file)).await;
        assert!(owner_of(app, &file).await.is_some(), "the draft's save");
        assert_eq!(visited(app, &file).await, StatusCode::OK);
    });
}

/// Giving a file its media item records every page that holds the file in its
/// text as a user of the media item, in as many statements for ten as for one.
#[test]
fn a_file_many_pages_embed_gets_its_owner_in_as_many_statements_as_one() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let mut counts = Vec::new();
        // The first may load what later ones find in memory.
        for pages in [1, 1, 10] {
            let file = upload(app, uploader).await;
            for _ in 0..pages {
                create(app, PAGE, uploader, true, LIVE_STAGE_ID, embeds(&file)).await;
            }
            let attached = create(app, PAGE, uploader, false, LIVE_STAGE_ID, shows(&file));
            let (_, statements) = statements_of(attached).await;
            let users: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM item_reference WHERE target_id = $1 \
                 AND field = 'field_body' AND source_live_published",
            )
            .bind(owner_of(app, &file).await)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert_eq!(users, pages);
            counts.push(statements.len());
        }
        assert_eq!(counts[1], counts[2], "{counts:?}");
    });
}

/// A file only a published translation uses, in a field or in its text, is
/// served to exactly who is served a file its original uses: whoever may view
/// the original, by its own status, stage, group and the plugins' votes. A
/// removed translation opens nothing, nor does one of an item taken down.
#[test]
fn a_translations_file_is_served_to_the_readers_of_its_original() {
    run_test(async {
        use trovato_kernel::file::{FileStatus, MediaScope};
        for app in [plain_site(), voting_site()] {
            let people = people(app).await;
            let uploader = people[&Viewer::Uploader].0;
            let author = people[&Viewer::Author].0;
            let stage = common::create_test_stage(app, "bg167").await;
            let mut group = None;
            for (what, item_type, by, published, on) in [
                ("published", PAGE, author, true, LIVE_STAGE_ID),
                ("a draft", PAGE, author, false, LIVE_STAGE_ID),
                ("a group's post", POST, Uuid::nil(), true, LIVE_STAGE_ID),
                ("on an internal stage", PAGE, Uuid::nil(), true, stage),
            ] {
                let its = upload(app, uploader).await;
                let translated = [
                    ("a field", upload(app, uploader).await),
                    ("text", upload(app, uploader).await),
                ];
                let page = create(app, item_type, by, published, on, shows(&its)).await;
                if item_type == POST {
                    let of = in_private_group(app, page).await;
                    app.state
                        .groups()
                        .add_member(of, people[&Viewer::Member].0, MemberState::Active)
                        .await
                        .expect("a member");
                    group = Some(of);
                }
                let answers = async |file: &Uploaded| {
                    let mut out = Vec::new();
                    for viewer in VIEWERS {
                        let (status, cache, _) = ask(app, &file.url(), &people[&viewer].1).await;
                        out.push((viewer, status, cache));
                    }
                    out
                };
                for (how, file) in &translated {
                    let alone = visited(app, file).await;
                    assert_eq!(alone, StatusCode::NOT_FOUND, "{what}, in {how}");
                }
                let items = app.state.items();
                let mut words = shows(&translated[0].1);
                let text = embeds(&translated[1].1);
                words
                    .as_object_mut()
                    .unwrap()
                    .extend(text.as_object().unwrap().clone());
                items
                    .save_translation(page, "it", "Tradotto", &words, &admin())
                    .await
                    .unwrap_or_else(|e| panic!("{what}: {e:#}"));
                let original = answers(&its).await;
                assert_eq!(
                    original[0].1 == StatusCode::OK,
                    what == "published",
                    "{what}: {original:?}"
                );
                let reader = signed_in(people[&Viewer::Reader].0, &[]);
                let scope = MediaScope::VisibleTo(
                    app.state
                        .items()
                        .media_viewer(&reader, &[LIVE_STAGE_ID])
                        .await,
                );
                for (how, file) in &translated {
                    let why = format!("{what}, in {how}");
                    assert!(owner_of(app, file).await.is_some(), "{why}");
                    assert_eq!(answers(file).await, original, "{why}");
                    // The count may say less than the rule, and never more.
                    assert_eq!(public_uses(app, file).await, 0, "{why}");
                    let name = &file.path.rsplit('/').next().unwrap()[33..];
                    let listed = app
                        .state
                        .files()
                        .list_filtered_media(
                            Some(FileStatus::Permanent),
                            None,
                            Some(name),
                            &scope,
                            "name",
                            5,
                            0,
                        )
                        .await
                        .unwrap();
                    assert_eq!(!listed.is_empty(), what == "published", "{why}: listed");
                    if what == "published" {
                        let row = items
                            .files_for_rows(&[file.id], &[page], str::to_string)
                            .await
                            .unwrap();
                        assert_eq!(row[&file.id].referenced_by, [page], "{why}");
                    }
                }
                if what == "published" {
                    for (published, status) in
                        [(false, StatusCode::NOT_FOUND), (true, StatusCode::OK)]
                    {
                        publish(app, page, published).await;
                        for (how, file) in &translated {
                            assert_eq!(visited(app, file).await, status, "{how}: {published}");
                            assert_eq!(served(app, file, &reader).await, published, "{how}");
                        }
                    }
                }
                items.delete_translation(page, "it").await.unwrap();
                for (how, file) in &translated {
                    let removed = answers(file).await;
                    let why = format!("{what}, in {how}: removed");
                    assert_eq!(removed[0].1, StatusCode::NOT_FOUND, "{why}");
                    assert_eq!(removed[1].1, StatusCode::NOT_FOUND, "{why}");
                    assert_eq!(removed[2].1, StatusCode::OK, "{why}: its uploader");
                }
            }
            assert!(group.is_some());
        }
    });
}

/// A photo of its own that a translation still holds, of a field made the same
/// in every language, is on no page: its file is refused, as the page shows
/// the original's. Turned back, it is served again. What the text links to
/// stays.
#[test]
fn a_value_a_translation_does_not_show_opens_no_file() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let name = format!("bg167_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let types = app.state.content_types();
        let fields = |each: bool| {
            json!({ "fields": [
                { "field_name": "field_image", "label": "Image", "field_type": "File",
                  "settings": { "translatable": each } },
                { "field_name": "field_body", "label": "Body", "field_type": "TextLong" }
            ]})
        };
        types
            .create(&name, "Photo page", None, fields(true))
            .await
            .expect("a type");
        let (photo, linked) = (upload(app, uploader).await, upload(app, uploader).await);
        let page = create(app, &name, Uuid::nil(), true, LIVE_STAGE_ID, json!({})).await;
        let words = json!({ "field_image": photo.id.to_string(),
                            "field_body": embeds(&linked)["field_body"] });
        let items = app.state.items();
        items
            .save_translation(page, "it", "Tradotto", &words, &admin())
            .await
            .unwrap();
        for each in [true, false, true] {
            types
                .replace(&name, "Photo page", None, fields(each))
                .await
                .expect("change the setting");
            let status = if each {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            };
            assert_eq!(visited(app, &photo).await, status, "own in each: {each}");
            assert_eq!(visited(app, &linked).await, StatusCode::OK);
            let row = items
                .files_for_rows(&[photo.id], &[page], str::to_string)
                .await
                .unwrap();
            assert_eq!(row[&photo.id].referenced_by.is_empty(), !each);
        }
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(page)
            .execute(&app.db)
            .await
            .unwrap();
        ItemType::delete(&app.db, &name)
            .await
            .expect("the type goes");
    });
}

/// A translation takes a file from nobody: the uploader of one whose media
/// item is another's, used by the translation of a draft alone, still reads it.
/// And it opens none on another site.
#[test]
fn a_translation_takes_a_file_from_nobody_and_opens_it_nowhere_else() {
    run_test(async {
        use trovato_kernel::tenant_scope::{Scope, scope};
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        old_media(app, Uuid::nil(), &file).await;
        let theirs = signed_in(uploader, &[]);
        assert!(served(app, &file, &theirs).await);
        let page = create(app, PAGE, Uuid::nil(), false, LIVE_STAGE_ID, json!({})).await;
        let items = app.state.items();
        items
            .save_translation(page, "it", "Tradotto", &embeds(&file), &admin())
            .await
            .unwrap();
        assert!(served(app, &file, &theirs).await, "still theirs to read");
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
        publish(app, page, true).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK);

        let there = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(there)
            .bind(format!("bg167_{}", there.simple()))
            .execute(&app.db)
            .await
            .unwrap();
        let elsewhere = Scope {
            tenant: there,
            network_host: false,
        };
        let visitor = visitor(app).await;
        assert!(!scope(elsewhere, served(app, &file, &visitor)).await);
    });
}

/// The media listing shows a signed in viewer the files they may open: what is
/// listed and what is served agree on every file of the table.
#[test]
fn the_listing_and_the_file_route_agree() {
    run_test(async {
        use trovato_kernel::file::{FileStatus, MediaScope};
        for app in [plain_site(), voting_site()] {
            // Asked in process, so nobody signs in.
            let mut people = BTreeMap::new();
            for viewer in VIEWERS {
                people.insert(viewer, (account(app).await, String::new()));
            }
            let files = files(app, &people).await;
            let permanent = Some(FileStatus::Permanent);
            for (viewer, extra) in [
                (Viewer::Reader, vec![]),
                (Viewer::Author, vec!["view own unpublished content"]),
                (Viewer::Editor, vec!["view any content", "edit any content"]),
                (Viewer::Member, vec![]),
                (Viewer::Overview, vec!["access media overview"]),
            ] {
                let ctx = signed_in(people[&viewer].0, &extra);
                let scope = MediaScope::VisibleTo(
                    app.state.items().media_viewer(&ctx, &[LIVE_STAGE_ID]).await,
                );
                for (name, file) in &files {
                    // The listing is of the stage the session reads, here
                    // Live; an address answers whoever may read the stage.
                    if *name == "on an internal stage" {
                        continue;
                    }
                    let filename = file.path.rsplit('/').next().unwrap();
                    let filename = &filename[33..];
                    let listed = app
                        .state
                        .files()
                        .list_filtered_media(permanent, None, Some(filename), &scope, "name", 5, 0)
                        .await
                        .unwrap()
                        .iter()
                        .any(|f| f.id == file.id);
                    assert_eq!(
                        listed,
                        *name != "in no item, uploaded" && served(app, file, &ctx).await,
                        "{name}, {viewer:?}: listed against served"
                    );
                }
            }
        }
    });
}

/// A file waiting on a stage is served to that stage's readers and to no
/// reader of Live, though a published page uses its media item.
#[test]
fn a_file_on_a_stage_is_not_served_to_live_readers() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        let page = create(app, PAGE, Uuid::nil(), true, LIVE_STAGE_ID, shows(&file)).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK);
        let stage = common::create_test_stage(app, "bg15ga").await;
        waits_on(app, &file, stage).await;
        let editor = signed_in(
            account(app).await,
            &["use stages", "view any content", "edit any content"],
        );
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
        for (who, ctx) in [
            ("a reader", signed_in(account(app).await, &[])),
            (
                "one who may view any content",
                signed_in(account(app).await, &["view any content"]),
            ),
            (
                "a reader of stages, while the stage does not use it",
                editor.clone(),
            ),
        ] {
            assert!(!served(app, &file, &ctx).await, "{who}");
        }
        // The stage's version of the page uses the media item.
        in_stage(app, page, stage, None, shows(&file)).await;
        assert!(served(app, &file, &editor).await, "a reader of the stage");
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
        assert!(!served(app, &file, &signed_in(uploader, &[])).await);
    });
}

/// The stage is asked before anything else a viewer holds: `access files`,
/// seeing every media item and having made the media item open a file waiting
/// on a stage only with `use stages`, and to no one once the stage is gone.
#[test]
fn a_file_on_a_stage_is_shut_to_every_grant_without_use_stages() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        create(app, PAGE, Uuid::nil(), true, LIVE_STAGE_ID, shows(&file)).await;
        let stage = common::create_test_stage(app, "bg15ga").await;
        waits_on(app, &file, stage).await;
        let (_, filer) = common::user_holding(app, "bg15ga", &["access files"]).await;
        let (_, both) = common::user_holding(app, "bg15ga", &["access files", "use stages"]).await;
        for url in [file.url(), file.derivative()] {
            assert_eq!(
                ask(app, &url, &filer).await.0,
                StatusCode::NOT_FOUND,
                "{url}"
            );
            assert_eq!(ask(app, &url, &both).await.0, StatusCode::OK, "{url}");
        }
        let grants = |stages: bool| {
            let id = Uuid::now_v7();
            let mut holders = vec![
                ("access files", signed_in(id, &["access files"])),
                ("sees all media", signed_in(id, &["access media overview"])),
                ("the author", signed_in(uploader, &[])),
            ];
            if stages {
                for (_, viewer) in &mut holders {
                    viewer.permissions.push("use stages".to_string());
                }
            }
            holders
        };
        for (who, viewer) in grants(false) {
            assert!(!served(app, &file, &viewer).await, "{who}");
        }
        for (who, viewer) in grants(true) {
            assert!(served(app, &file, &viewer).await, "{who}, who reads stages");
        }
        waits_on(app, &file, Uuid::now_v7()).await;
        for (who, viewer) in grants(true) {
            assert!(!served(app, &file, &viewer).await, "{who}, the stage gone");
        }
        assert!(!served(app, &file, &admin()).await, "the stage gone");
    });
}

/// Make `file` one that waits on `stage`.
async fn waits_on(app: &TestApp, file: &Uploaded, stage: Uuid) {
    sqlx::query("UPDATE file_managed SET media_stage_id = $2 WHERE id = $1")
        .bind(file.id)
        .bind(stage)
        .execute(&app.db)
        .await
        .expect("file_managed has a stage column");
}

/// An item using a file that waits on a stage is judged as that stage reads
/// it: by the status and the values of its version there, not of its row on
/// Live. The same where a plugin votes.
#[test]
fn a_stage_judges_its_file_by_its_own_version_of_the_page() {
    run_test(async {
        for app in [plain_site(), voting_site()] {
            let uploader = account(app).await;
            let stage = common::create_test_stage(app, "bg15ga").await;
            let reader = signed_in(account(app).await, &["use stages"]);
            // `(published on Live, published in the stage)`.
            for (live, staged) in [(true, false), (false, true)] {
                let file = upload(app, uploader).await;
                let page = create(app, PAGE, Uuid::nil(), live, LIVE_STAGE_ID, shows(&file)).await;
                in_stage(app, page, stage, Some(staged), shows(&file)).await;
                waits_on(app, &file, stage).await;
                assert_eq!(
                    served(app, &file, &reader).await,
                    staged,
                    "on Live: {live}, in the stage: {staged}"
                );
            }
            // The page names an unpublished media item, which opens nothing,
            // and in the stage it holds the file.
            for in_the_stage in [true, false] {
                let file = upload(app, uploader).await;
                let media = old_media(app, uploader, &file).await;
                sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
                    .bind(media)
                    .execute(&app.db)
                    .await
                    .unwrap();
                let (live, staged) = if in_the_stage {
                    (shows_media(media), shows(&file))
                } else {
                    (shows(&file), shows_media(media))
                };
                let page = create(app, PAGE, Uuid::nil(), true, LIVE_STAGE_ID, json!({})).await;
                save(app, page, live).await;
                in_stage(app, page, stage, None, staged).await;
                waits_on(app, &file, stage).await;
                assert_eq!(served(app, &file, &reader).await, in_the_stage);
            }
        }
    });
}

/// Save `fields`, and `status` when given, as `stage`'s version of `item`.
async fn in_stage(app: &TestApp, item: Uuid, stage: Uuid, published: Option<bool>, fields: Value) {
    app.state
        .items()
        .update_in_stage(
            item,
            UpdateItem {
                status: published.map(i16::from),
                fields: Some(fields),
                ..no_change()
            },
            stage,
            &admin(),
        )
        .await
        .expect("save in the stage")
        .expect("the item");
}

/// Naming a media item does not hold its file: an editor who may not open the
/// file cannot attach it to a page that names the media item alone, nor to one
/// only a stage's version of which holds it. A page that holds the file
/// already is saved with it.
#[test]
fn a_page_naming_a_media_item_does_not_let_an_editor_attach_its_file() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let editor = signed_in(account(app).await, &["edit any content"]);
        let try_save = |page: Uuid, fields: Value| {
            let editor = editor.clone();
            async move {
                let input = UpdateItem {
                    fields: Some(fields),
                    ..no_change()
                };
                app.state.items().update(page, input, &editor).await
            }
        };
        // A media item kept as a draft, which the page names.
        let file = upload(app, uploader).await;
        let media = old_media(app, uploader, &file).await;
        sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
            .bind(media)
            .execute(&app.db)
            .await
            .unwrap();
        let page = create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows_media(media)).await;
        // A file only the stage's version of the page holds.
        let staged = upload(app, uploader).await;
        let staged_page = create(app, PAGE, uploader, true, LIVE_STAGE_ID, json!({})).await;
        let stage = common::create_test_stage(app, "bg15ga").await;
        in_stage(app, staged_page, stage, None, shows(&staged)).await;

        for (page, file) in [(page, &file), (staged_page, &staged)] {
            assert!(!served(app, file, &editor).await);
            for fields in [shows(file), embeds(file)] {
                let refused = try_save(page, fields.clone()).await;
                assert!(
                    refused.as_ref().is_err_and(|e| e
                        .downcast_ref::<trovato_kernel::content::WriteDenied>()
                        .is_some()),
                    "{fields}: {refused:?}"
                );
            }
            save(app, page, shows(file)).await;
            sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
                .bind(page)
                .execute(&app.db)
                .await
                .unwrap();
            app.state.items().invalidate(page);
            assert!(!served(app, file, &editor).await, "a draft's file");
            try_save(page, shows(file))
                .await
                .expect("a page keeps the file it holds")
                .expect("the page");
        }
    });
}

/// A page that takes a file in its text while the file is being given its
/// media item waits for that, and is then recorded as using the media item.
#[test]
fn a_page_embedding_a_file_while_it_gets_an_owner_keeps_showing_it() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        // Kept already, so nothing but its owner is to be written of it.
        app.state.files().mark_permanent(file.id).await.unwrap();
        // What `adopt_files` does in another item's write, not yet committed.
        let mut other = app.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM file_managed WHERE id = $1 FOR NO KEY UPDATE")
            .bind(file.id)
            .execute(&mut *other)
            .await
            .unwrap();
        let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *other)
            .await
            .unwrap();
        let media = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, item_group_id) \
             VALUES ($1, $2, 'bg15ga', $3, 0, 1, 1, 0, 0, $4, 'en', $1)",
        )
        .bind(media)
        .bind(OLD_MEDIA)
        .bind(uploader)
        .bind(json!({ "field_file": file.id.to_string() }))
        .execute(&mut *other)
        .await
        .unwrap();
        sqlx::query("UPDATE file_managed SET media_id = $2 WHERE id = $1")
            .bind(file.id)
            .bind(media)
            .execute(&mut *other)
            .await
            .unwrap();
        let fields = embeds(&file);
        let page = tokio::spawn(create(app, PAGE, uploader, true, LIVE_STAGE_ID, fields));
        // Until the page's write waits for the other, or is done.
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(blocker)
            .fetch_one(&app.db)
            .await
            .unwrap();
            if waiting || page.is_finished() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        other.commit().await.unwrap();
        page.await.expect("the page is saved");
        assert_eq!(owner_of(app, &file).await, Some(media));
        assert_eq!(visited(app, &file).await, StatusCode::OK);
    });
}

/// A file is never another site's to serve, whoever asks and whatever uses it.
#[test]
fn a_file_is_never_served_on_another_site() {
    run_test(async {
        use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        use trovato_kernel::tenant_scope::{Scope, scope};
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows(&file)).await;
        let there = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(there)
            .bind(format!("bg15ga_{}", there.simple()))
            .execute(&app.db)
            .await
            .unwrap();
        let everyone = [
            visitor(app).await,
            signed_in(uploader, &["access media overview", "access files"]),
            admin(),
        ];
        for viewer in &everyone {
            let on = |tenant| Scope {
                tenant,
                network_host: false,
            };
            assert!(scope(on(DEFAULT_TENANT_ID), served(app, &file, viewer)).await);
            assert!(
                !scope(on(there), served(app, &file, viewer)).await,
                "{viewer:?}"
            );
        }
    });
}

/// `count` items of `item_type` using the media item `media`, written as rows.
///
/// The first is written through the item triggers, and the others are copies
/// of it but for their ids and times, written with the triggers off
/// ([`common::triggers`], as `gather_batch_test` seeds). The
/// triggers derive a row from its type, title and values, which the copies
/// share, so each column holds what the triggers would have written; the
/// assertion below holds every copy to the first. Through the triggers, whose
/// search vector and kind look up the type for each row, the 30,000 rows this
/// file seeds were a fifth of its work.
async fn many_uses(app: &TestApp, media: Uuid, item_type: &str, count: i32) -> String {
    let marker = Uuid::now_v7().simple().to_string();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                           sticky, fields, language, item_group_id) \
         SELECT md5($1 || n)::uuid, $2, $1, $3, 0, n, n, 0, 0, '{}', 'en', md5($1 || n)::uuid \
         FROM generate_series(1, 1) n",
    )
    .bind(&marker)
    .bind(item_type)
    .bind(Uuid::nil())
    .execute(&app.db)
    .await
    .expect("seed the first item");
    let mut seed = common::triggers::begin_without_triggers(&app.db, &["item"]).await;
    // The first insert's values, and what its triggers set.
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                           sticky, fields, language, item_group_id, \
                           kind, search_vector, filter_values) \
         SELECT md5($1 || n)::uuid, first.type, $1, first.author_id, 0, n, n, 0, 0, '{}', \
                'en', md5($1 || n)::uuid, \
                first.kind, first.search_vector, first.filter_values \
         FROM item first, generate_series(2, $2) n WHERE first.id = md5($1 || 1)::uuid",
    )
    .bind(&marker)
    .bind(count)
    .execute(&mut *seed)
    .await
    .expect("seed the copies");
    common::triggers::commit_with_triggers(seed, &["item"]).await;
    // Each row against the first with the first's id and times swapped for its
    // own: every other column, those added later too, must be equal. Compared
    // as records, row by row, rather than as distinct JSONB values, which
    // spilled a sort of 10,000 rows to disk and took seconds on a busy server.
    let (rows, differing): (i64, i64) = sqlx::query_as(
        "SELECT count(*), \
                count(*) FILTER (WHERE jsonb_populate_record(first, jsonb_build_object( \
                    'id', i.id, 'item_group_id', i.item_group_id, \
                    'created', i.created, 'changed', i.changed)) IS DISTINCT FROM i) \
         FROM item i, item first \
         WHERE first.id = md5($1 || 1)::uuid AND i.title = $1",
    )
    .bind(&marker)
    .fetch_one(&app.db)
    .await
    .expect("compare the copies with the first");
    assert_eq!(
        (rows, differing),
        (i64::from(count), 0),
        "one row, {count} times"
    );
    sqlx::query(
        "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                     source_live_published, tenant_id) \
         SELECT $1, id, 'field_media', stage_id, false, tenant_id FROM item WHERE title = $2",
    )
    .bind(media)
    .bind(&marker)
    .execute(&app.db)
    .await
    .expect("seed the references");
    marker
}

/// Run `sql`, which locks a table as `ANALYZE` does. The site builds its field
/// indexes concurrently in the background, and PostgreSQL ends one of the two
/// when each waits for the other: this one is run again.
async fn maintain(app: &TestApp, sql: &'static str) {
    while let Err(e) = sqlx::query(sql).execute(&app.db).await {
        let deadlock = e
            .as_database_error()
            .is_some_and(|e| e.code().as_deref() == Some("40P01"));
        assert!(deadlock, "{sql}: {e}");
    }
}

/// 10,000 drafts and one published page use a media item: the published use is
/// found by the index of published uses, and no table is read whole. Larger
/// tables only make that dearer beside an index.
#[test]
fn one_published_use_among_ten_thousand_drafts_is_found_by_its_index() {
    run_test(async {
        site(&ONCE, None);
        static ONCE: OnceLock<TestApp> = OnceLock::new();
        let app = ONCE.get().unwrap();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        let media = old_media(app, uploader, &file).await;
        many_uses(app, media, PAGE, 10_000).await;
        create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows_media(media)).await;
        // Files enough that reading them all costs more than their index. They go
        // with the site's own database.
        sqlx::query(
            "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
                                       created, changed) \
             SELECT gen_random_uuid(), $1, 'seed.txt', 'local://seed-' || n || '.txt', \
                    'text/plain', 1, 1, n, n FROM generate_series(1, 10000) n",
        )
        .bind(uploader)
        .execute(&app.db)
        .await
        .expect("seed the files");
        for sql in [
            "ALTER TABLE item_reference SET (autovacuum_enabled = false)",
            "ALTER TABLE item SET (autovacuum_enabled = false)",
            "ALTER TABLE file_managed SET (autovacuum_enabled = false)",
            // Of a site whose media items are used five times each on average.
            "ALTER TABLE item_reference ALTER COLUMN target_id SET (n_distinct = -0.2)",
            "ANALYZE item_reference",
            "ANALYZE item",
            "ANALYZE file_managed",
        ] {
            maintain(app, sql).await;
        }
        let visitor = visitor(app).await;
        let (open, statements) = statements_of(served(app, &file, &visitor)).await;
        assert!(open, "the published page uses it: {statements:#?}");
        let decides: Vec<&String> = statements
            .iter()
            .filter(|s| s.contains("source_live_published"))
            .collect();
        assert_eq!(decides.len(), 1, "one statement decides: {statements:#?}");
        // Unbound: the generic plan is the one a kept statement settles on.
        use sqlx::Row;
        let plan: Value = sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "EXPLAIN (GENERIC_PLAN, FORMAT JSON) {}",
            decides[0]
        )))
        .fetch_one(&app.db)
        .await
        .expect("explain the statement")
        .get(0);
        let mut nodes = Vec::new();
        walk(&plan[0]["Plan"], &mut nodes);
        assert!(
            nodes
                .iter()
                .any(|n| n["Index Name"] == "item_reference_published"),
            "the published uses are read by their index: {plan:#}"
        );
        for table in ["item_reference", "item", "file_managed"] {
            assert!(
                !nodes
                    .iter()
                    .any(|n| n["Node Type"] == "Seq Scan" && n["Relation Name"] == table),
                "{table} is never read whole: {plan:#}"
            );
        }
    });
}

/// Every node of `plan`, depth first.
fn walk(plan: &Value, nodes: &mut Vec<Value>) {
    nodes.push(plan.clone());
    for child in plan["Plans"].as_array().into_iter().flatten() {
        walk(child, nodes);
    }
}

/// How many of `statements` decide a file from the uses of its media item.
fn decisions(statements: &[String]) -> usize {
    statements
        .iter()
        .filter(|s| s.contains("source_live_published"))
        .count()
}

/// 10,000 private uses and no public one: the exact answer takes the
/// statements one use takes, whether a plugin votes or not, and no use past
/// the first thousands is forgotten.
#[test]
fn ten_thousand_private_uses_are_decided_in_one_statement() {
    run_test(async {
        // A site of its own where plugins vote: this many drafts would fill the
        // listing's limit on the rows it asks them about for the other tests.
        static VOTING: OnceLock<TestApp> = OnceLock::new();
        for app in [plain_site(), site(&VOTING, Some("trovato_blog"))] {
            let (uploader, writer) = (account(app).await, account(app).await);
            let visitor = visitor(app).await;
            let one = upload(app, uploader).await;
            let media = old_media(app, uploader, &one).await;
            many_uses(app, media, PAGE, 1).await;
            // The first decision may load what later ones find in memory.
            served(app, &one, &visitor).await;
            let (open, one_use) = statements_of(served(app, &one, &visitor)).await;
            assert!(!open);
            assert_eq!(decisions(&one_use), 1, "{one_use:#?}");

            let file = upload(app, uploader).await;
            let media = old_media(app, uploader, &file).await;
            // The plugins are asked about the drafts, one at a time: more of them
            // than the 1,000 rows a listing asks about.
            let drafts = many_uses(app, media, PAGE, 1_500).await;
            let grouped = many_uses(app, media, POST, 8_500).await;
            let anchor = create(app, POST, Uuid::nil(), true, LIVE_STAGE_ID, json!({})).await;
            let group = in_private_group(app, anchor).await;
            sqlx::query(
                "INSERT INTO group_relationship (id, group_id, kind, target_type, target_id, created) \
                 SELECT gen_random_uuid(), $1, 'content', 'item', id, 1 FROM item WHERE title = $2",
            )
            .bind(group)
            .bind(&grouped)
            .execute(&app.db)
            .await
            .expect("put the posts in a private group");
            // As autovacuum keeps them on a site that grew to this.
            for table in [
                "ANALYZE item",
                "ANALYZE item_reference",
                "ANALYZE group_relationship",
            ] {
                maintain(app, table).await;
            }
            let started = std::time::Instant::now();
            let (open, statements) = statements_of(served(app, &file, &visitor)).await;
            println!(
                "10,000 private uses: {} statements in {:?}",
                statements.len(),
                started.elapsed()
            );
            assert!(!open, "no use is public");
            assert_eq!(
                statements.len(),
                one_use.len(),
                "as many statements as one use takes: {statements:#?}"
            );
            assert_eq!(
                decisions(&statements),
                1,
                "one statement decides over every use: {statements:#?}"
            );
            // The last use by age is the one its author may view.
            sqlx::query(
                "UPDATE item SET author_id = $1 WHERE id = \
                 (SELECT id FROM item WHERE title = $2 ORDER BY id DESC LIMIT 1)",
            )
            .bind(writer)
            .bind(&drafts)
            .execute(&app.db)
            .await
            .unwrap();
            let writer = signed_in(writer, &["view own unpublished content"]);
            let (open, statements) = statements_of(served(app, &file, &writer)).await;
            assert!(open, "one of the 10,000 is the writer's own draft");
            assert_eq!(statements.len(), one_use.len());
            assert_eq!(decisions(&statements), 1);
        }
    });
}

/// Unpublishing a media item, deleting it, deleting its file (which deletes a
/// media item made for it) and erasing its author each queue
/// the addresses of its files for purge at the edge, and the public answers
/// carry the tag those purges name.
#[test]
fn a_media_item_taken_down_purges_its_files_at_the_edge() {
    run_test(async {
        static SITE: OnceLock<TestApp> = OnceLock::new();
        let app = site(&SITE, Some("trovato_cdn_purge_http"));
        let uploader = account(app).await;
        let mut taken_down = Vec::new();
        for published in [true, true] {
            let file = upload(app, uploader).await;
            let media = create(
                app,
                "image",
                uploader,
                published,
                LIVE_STAGE_ID,
                json!({ "file": file.id.to_string(), "alt": "A square" }),
            )
            .await;
            create(app, PAGE, Uuid::nil(), true, LIVE_STAGE_ID, shows(&file)).await;
            taken_down.push((file, media));
        }
        let (unpublished, media) = &taken_down[0];
        for url in [unpublished.url(), unpublished.derivative()] {
            let response = app
                .request(Request::get(&url).body(Body::empty()).unwrap())
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response
                    .headers()
                    .get("surrogate-key")
                    .and_then(|v| v.to_str().ok()),
                Some(unpublished.url().as_str()),
                "{url} carries the file's tag"
            );
        }

        purged(app).await;
        app.state
            .items()
            .update(
                *media,
                UpdateItem {
                    status: Some(0),
                    ..no_change()
                },
                &admin(),
            )
            .await
            .unwrap();
        let tags = purged(app).await;
        assert!(
            tags.contains(&unpublished.url()),
            "unpublished: {} in {tags:?}",
            unpublished.url()
        );

        let (deleted, media) = &taken_down[1];
        app.state.items().delete(*media, &admin()).await.unwrap();
        let tags = purged(app).await;
        assert!(
            tags.contains(&deleted.url()),
            "deleted: {} in {tags:?}",
            deleted.url()
        );

        // The media item an attachment was given goes with its file.
        let attached = upload(app, uploader).await;
        create(
            app,
            PAGE,
            Uuid::nil(),
            true,
            LIVE_STAGE_ID,
            shows(&attached),
        )
        .await;
        let media = owner_of(app, &attached).await.expect("an owner");
        purged(app).await;
        assert!(app.state.files().delete(attached.id).await.unwrap());
        assert!(Item::find_by_id(&app.db, media).await.unwrap().is_none());
        let tags = purged(app).await;
        assert!(
            tags.contains(&attached.url()),
            "its file deleted: {} in {tags:?}",
            attached.url()
        );

        let author = account(app).await;
        let erased = upload(app, uploader).await;
        create(
            app,
            "image",
            author,
            true,
            LIVE_STAGE_ID,
            json!({ "file": erased.id.to_string(), "alt": "A square" }),
        )
        .await;
        purged(app).await;
        assert!(
            app.state
                .users()
                .delete(author, &admin(), app.state.session_registry())
                .await
                .expect("erase the author")
        );
        let tags = purged(app).await;
        assert!(
            tags.contains(&erased.url()),
            "erased: {} in {tags:?}",
            erased.url()
        );
    });
}

/// What the next drain of the purge queue sends. Only this test drains.
async fn purged(app: &TestApp) -> Vec<String> {
    use trovato_kernel::edge_cache::{DrainOutcome, drain_now};
    match drain_now(&app.state).await {
        DrainOutcome::Dispatched { tags, all } => {
            assert!(!all, "named tags, not everything");
            tags
        }
        DrainOutcome::Nothing => Vec::new(),
        other => panic!("the drain did not finish: {other:?}"),
    }
}

// =============================================================================
// The count of public uses (BG15 part 6b)
// =============================================================================

/// Publish or unpublish `item` through `ItemService`, as its form does.
async fn publish(app: &TestApp, item: Uuid, published: bool) {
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

/// The count follows what a visitor may see: a page published, unpublished,
/// put in a group and taken out of it, saved without the file and deleted.
#[test]
fn the_count_of_public_uses_follows_the_pages() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let live = LIVE_STAGE_ID;
        let file = upload(app, uploader).await;
        let page = create(app, PAGE, uploader, false, live, shows(&file)).await;
        assert_eq!(public_uses(app, &file).await, 0, "a draft");
        for published in [true, false, true] {
            publish(app, page, published).await;
            assert_eq!(public_uses(app, &file).await, i64::from(published));
            let status = visited(app, &file).await;
            assert_eq!(status == StatusCode::OK, published, "{status}");
        }
        let text = create(app, PAGE, uploader, true, live, embeds(&file)).await;
        assert_eq!(public_uses(app, &file).await, 2, "and one in a text");
        save(app, text, json!({ "field_body": "Nothing to see" })).await;
        assert_eq!(public_uses(app, &file).await, 1, "taken out of the text");
        let post = create(app, POST, uploader, true, live, shows(&file)).await;
        assert_eq!(public_uses(app, &file).await, 2);
        app.state.items().delete(page, &admin()).await.unwrap();
        assert_eq!(public_uses(app, &file).await, 1, "the page is deleted");

        let group = in_private_group(app, post).await;
        assert_eq!(public_uses(app, &file).await, 0, "in a private group");
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
        // A save of the grouped post does not count it again.
        publish(app, post, false).await;
        publish(app, post, true).await;
        assert_eq!(public_uses(app, &file).await, 0, "still in the group");
        app.state
            .groups()
            .remove_content(group, post)
            .await
            .unwrap();
        assert_eq!(public_uses(app, &file).await, 1, "out of the group");
        assert_eq!(visited(app, &file).await, StatusCode::OK);
    });
}

/// A group that is deleted lets go of its posts, which are then public.
#[test]
fn a_deleted_groups_posts_are_counted_again() {
    run_test(async {
        let app = plain_site();
        let file = upload(app, account(app).await).await;
        let live = LIVE_STAGE_ID;
        let post = create(app, POST, Uuid::nil(), true, live, shows(&file)).await;
        let group = in_private_group(app, post).await;
        assert_eq!(public_uses(app, &file).await, 0);
        app.state.items().delete(group, &admin()).await.unwrap();
        assert_eq!(public_uses(app, &file).await, 1);
        assert_eq!(visited(app, &file).await, StatusCode::OK);
    });
}

/// A file a public page uses is served by the statement that reads it, which
/// looks its count up by its primary key; nothing asks who may view the page.
#[test]
fn a_file_with_a_public_use_is_served_after_one_primary_key_read() {
    run_test(async {
        for app in [plain_site(), voting_site()] {
            let uploader = account(app).await;
            let file = upload(app, uploader).await;
            create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows(&file)).await;
            let reader = signed_in(account(app).await, &[]);
            for viewer in [visitor(app).await, reader] {
                let (open, statements) = statements_of(served(app, &file, &viewer)).await;
                assert!(open);
                assert_eq!(statements.len(), 1, "{statements:#?}");
                assert!(statements[0].contains("item_aggregate"), "{statements:#?}");
                assert_eq!(decisions(&statements), 0);
            }
            // The count opens nothing to a viewer who may not read content.
            let mut outsider = UserContext::anonymous();
            outsider.permissions.clear();
            assert!(!served(app, &file, &outsider).await);
        }
    });
}

/// A published page that names a media item, not its file, opens the file while
/// the media item is one its readers may see, and not a moment longer.
#[test]
fn a_page_naming_a_media_item_shows_its_file_only_while_it_is_shown() {
    run_test(async {
        for app in [plain_site(), voting_site()] {
            let uploader = account(app).await;
            let file = upload(app, uploader).await;
            let media = create(
                app,
                "image",
                uploader,
                false,
                LIVE_STAGE_ID,
                json!({ "file": file.id.to_string(), "alt": "A square" }),
            )
            .await;
            let page = create(app, PAGE, uploader, true, LIVE_STAGE_ID, json!({})).await;
            save(app, page, shows_media(media)).await;
            assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND, "a draft");
            for published in [true, false, true] {
                publish(app, media, published).await;
                let status = visited(app, &file).await;
                assert_eq!(status == StatusCode::OK, published, "{status}");
            }
            let post = create(app, POST, uploader, true, LIVE_STAGE_ID, json!({})).await;
            let group = in_private_group(app, post).await;
            sqlx::query(
                "INSERT INTO group_relationship \
                 (id, group_id, kind, target_type, target_id, created) \
                 VALUES (gen_random_uuid(), $1, 'content', 'item', $2, 1)",
            )
            .bind(group)
            .bind(media)
            .execute(&app.db)
            .await
            .unwrap();
            assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND, "grouped");
        }
    });
}

/// A file waiting on a stage is not a visitor's however many public pages its
/// media item counts.
#[test]
fn a_public_use_does_not_open_a_file_waiting_on_a_stage() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows(&file)).await;
        assert_eq!(public_uses(app, &file).await, 1);
        assert_eq!(visited(app, &file).await, StatusCode::OK);
        let stage = common::create_test_stage(app, "bg15gb").await;
        waits_on(app, &file, stage).await;
        assert_eq!(public_uses(app, &file).await, 1, "the page still uses it");
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
        assert!(!served(app, &file, &signed_in(account(app).await, &[])).await);
    });
}

/// A media item on an Internal stage is not shown to a visitor by its uses.
#[test]
fn a_media_item_on_an_internal_stage_keeps_its_file() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows(&file)).await;
        let stage = common::create_test_stage(app, "bg15gb").await;
        sqlx::query("UPDATE item SET stage_id = $2 WHERE id = $1")
            .bind(owner_of(app, &file).await)
            .bind(stage)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(public_uses(app, &file).await, 1);
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
    });
}

/// A page taken down past the kernel's own writes, as a plugin holding the
/// `item` table may, shuts the file though the count has not heard of it.
#[test]
fn a_count_that_is_too_high_opens_nothing() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        let page = create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows(&file)).await;
        sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
            .bind(page)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(public_uses(app, &file).await, 1, "the count is behind");
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
    });
}

/// `trovato aggregates rebuild media_public_uses` counts what is there, from
/// any count and on a site upgraded with none.
#[test]
fn the_rebuild_counts_the_public_uses_again() {
    run_test(async {
        // A site of its own: a rebuild recounts every media item of a site.
        static OWN: OnceLock<TestApp> = OnceLock::new();
        let app = site(&OWN, None);
        let uploader = account(app).await;
        let live = LIVE_STAGE_ID;
        let file = upload(app, uploader).await;
        create(app, PAGE, uploader, true, live, shows(&file)).await;
        create(app, PAGE, uploader, true, live, embeds(&file)).await;
        create(app, PAGE, uploader, false, live, shows(&file)).await;
        let media = owner_of(app, &file).await.unwrap();
        for wrong in [
            "DELETE FROM item_aggregate WHERE name = 'media_public_uses' AND key = $1",
            "UPDATE item_aggregate SET value = 7 WHERE name = 'media_public_uses' AND key = $1",
        ] {
            sqlx::query(wrong)
                .bind(media.to_string())
                .execute(&app.db)
                .await
                .unwrap();
            trovato_kernel::aggregate::rebuild(&app.db, Some("media_public_uses"), None)
                .await
                .expect("rebuild");
            assert_eq!(public_uses(app, &file).await, 2, "{wrong}");
        }
    });
}

/// A file placed in a text by its address belongs to a media item once the
/// item is saved, on Live or in a stage, and a permanent one with no media item
/// is served to nobody but who uploaded it.
#[test]
fn a_file_placed_in_a_text_gets_its_media_item() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let live = LIVE_STAGE_ID;
        let file = upload(app, uploader).await;
        let page = create(app, PAGE, Uuid::nil(), true, live, embeds(&file)).await;
        let media = owner_of(app, &file).await.expect("a media item");
        assert_eq!(visited(app, &file).await, StatusCode::OK);

        let staged = upload(app, uploader).await;
        let stage = common::create_test_stage(app, "bg15gb").await;
        in_stage(app, page, stage, None, embeds(&staged)).await;
        assert!(owner_of(app, &staged).await.is_some(), "saved in a stage");
        let status: i16 = sqlx::query_scalar("SELECT status FROM file_managed WHERE id = $1")
            .bind(staged.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(status, 1, "and kept");

        // With no owner, only its uploader has it, until the page is saved.
        app.state.items().delete(media, &admin()).await.unwrap();
        assert_eq!(owner_of(app, &file).await, None);
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
        assert!(served(app, &file, &signed_in(uploader, &[])).await);
        save(app, page, embeds(&file)).await;
        assert!(owner_of(app, &file).await.is_some());
        assert_eq!(visited(app, &file).await, StatusCode::OK);
    });
}

/// Past a handful of uses whose items a statement took down behind the count,
/// the read of the file looks no further, however many there are, and the exact
/// rule finds the page that is still public.
#[test]
fn a_count_far_too_high_reads_a_bounded_number_of_uses() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        create(app, PAGE, uploader, false, LIVE_STAGE_ID, shows(&file)).await;
        let media = owner_of(app, &file).await.unwrap();
        let marker = many_uses(app, media, PAGE, 500).await;
        sqlx::query(
            "UPDATE item_reference SET public_use = TRUE \
             WHERE source_id IN (SELECT id FROM item WHERE title = $1)",
        )
        .bind(&marker)
        .execute(&app.db)
        .await
        .unwrap();
        // The public page is the last of them.
        create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows(&file)).await;
        for sql in ["ANALYZE item_reference", "ANALYZE item"] {
            maintain(app, sql).await;
        }
        let visitor = visitor(app).await;
        let (open, statements) = statements_of(served(app, &file, &visitor)).await;
        assert!(open, "the page is public: {statements:#?}");
        let read = statements
            .iter()
            .find(|s| s.contains("item_aggregate"))
            .expect("the read of the file");
        use sqlx::Row;
        let plan: Value = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN (ANALYZE, FORMAT JSON) {read}"
        )))
        .bind(Vec::<String>::new())
        .bind(vec![file.id])
        .bind(None::<Uuid>)
        // No public address, and so no site to serve one (hosted tenancy S16).
        .bind(Vec::<String>::new())
        .bind(None::<Uuid>)
        .fetch_one(&app.db)
        .await
        .expect("explain the read")
        .get(0);
        let mut nodes = Vec::new();
        walk(&plan[0]["Plan"], &mut nodes);
        // Rows of the uses and of the items behind them, and index entries.
        let of_a_use = |n: &&Value| {
            ["item_reference", "item"]
                .iter()
                .any(|t| n["Relation Name"] == *t)
                || n["Node Type"] == "Bitmap Index Scan"
        };
        let uses = nodes
            .iter()
            .filter(of_a_use)
            .map(|n| {
                n["Actual Rows"].as_f64().unwrap_or(0.0) * n["Actual Loops"].as_f64().unwrap_or(0.0)
            })
            .fold(0.0, f64::max);
        assert!(
            (1.0..=8.0).contains(&uses),
            "{uses} uses are read: {plan:#}"
        );
    });
}

/// Two pages show a file whose media item is deleted. Once one of them, a
/// draft, is saved and the file has a media item again, saving the other as it
/// is brings its reference back too, and the file with it.
#[test]
fn a_page_saved_as_it_is_gets_back_a_file_another_page_gave_a_media_item() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let live = LIVE_STAGE_ID;
        for shown in [shows as fn(&Uploaded) -> Value, embeds] {
            let file = upload(app, uploader).await;
            let public = create(app, PAGE, Uuid::nil(), true, live, shown(&file)).await;
            let draft = create(app, PAGE, Uuid::nil(), false, live, shown(&file)).await;
            // A second revision each, as a page that has been edited has.
            save(app, public, shown(&file)).await;
            save(app, draft, shown(&file)).await;
            let media = owner_of(app, &file).await.unwrap();
            app.state.items().delete(media, &admin()).await.unwrap();
            assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);

            save(app, draft, shown(&file)).await;
            assert!(owner_of(app, &file).await.is_some());
            assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND, "a draft");
            save(app, public, shown(&file)).await;
            assert_eq!(visited(app, &file).await, StatusCode::OK);
            assert_eq!(public_uses(app, &file).await, 1);
            let uses: i64 =
                sqlx::query_scalar("SELECT count(*) FROM item_reference WHERE target_id = $1")
                    .bind(owner_of(app, &file).await)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_eq!(uses, 2, "both pages use it");
        }
    });
}

/// A content type of the test's own, taken away with it.
async fn own_type(app: &TestApp) -> String {
    let name = format!("bg15gb_{}", &Uuid::now_v7().simple().to_string()[20..]);
    ItemType::create(
        &app.db,
        CreateItemType {
            type_name: name.clone(),
            label: name.clone(),
            description: None,
            has_title: Some(true),
            title_label: None,
            plugin: "core".to_string(),
            settings: Some(json!({ "fields": [
                { "field_name": "field_image", "label": "Image", "field_type": "File",
                  "cardinality": -1 }] })),
            kind: "content".to_string(),
        },
    )
    .await
    .expect("create a type");
    app.state.content_types().reload_from_db().await.unwrap();
    name
}

/// A group type one site owns closes nothing on another: the items of a type of
/// that name there are no groups.
#[test]
fn a_group_type_of_one_site_leaves_the_counts_of_the_others() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let live = LIVE_STAGE_ID;
        let name = own_type(app).await;
        let file = upload(app, uploader).await;
        let page = create(app, &name, uploader, true, live, shows(&file)).await;
        assert_eq!(public_uses(app, &file).await, 1);

        let site = Uuid::now_v7();
        let machine_name = format!("s{}", &site.simple().to_string()[20..]);
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(&machine_name)
            .execute(&app.db)
            .await
            .unwrap();
        // As that site's own form leaves it, for a type of its own of that name.
        sqlx::query(
            "INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id) \
             SELECT $1, 'Club', config, 1, 1, $2 FROM group_type WHERE machine_name = $3",
        )
        .bind(&name)
        .bind(site)
        .bind(GROUP)
        .execute(&app.db)
        .await
        .unwrap();
        publish(app, page, false).await;
        assert_eq!(public_uses(app, &file).await, 0, "a draft");
        publish(app, page, true).await;
        assert_eq!(public_uses(app, &file).await, 1, "not this site's type");
        create(app, &name, uploader, true, live, shows(&file)).await;
        assert_eq!(public_uses(app, &file).await, 2, "nor for a new item");
    });
}

/// A new group type waits for the writes of items of its own type, whose uses it
/// then closes, and for no other: a write of references elsewhere, still open,
/// does not hold it up.
#[test]
fn a_new_group_type_waits_for_its_own_items_alone() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let name = own_type(app).await;
        let file = upload(app, uploader).await;
        let item = create(app, &name, uploader, false, LIVE_STAGE_ID, shows(&file)).await;
        assert_eq!(public_uses(app, &file).await, 0, "a draft");

        // Some other item's references are being written.
        let mut elsewhere = app.db.begin().await.unwrap();
        sqlx::query("DELETE FROM item_reference WHERE source_id = $1")
            .bind(Uuid::now_v7())
            .execute(&mut *elsewhere)
            .await
            .unwrap();
        // The draft is published by a transaction that has not ended.
        let mut writer = app.db.begin().await.unwrap();
        sqlx::query("UPDATE item SET status = 1 WHERE id = $1")
            .bind(item)
            .execute(&mut *writer)
            .await
            .unwrap();
        let fields = shows(&file);
        let row = trovato_kernel::content::item_write::ItemRow {
            id: item,
            item_type: &name,
            fields: &fields,
        };
        trovato_kernel::content::item_write::apply_row_effects(
            &mut writer,
            Some(row),
            Some(row),
            trovato_kernel::content::item_write::WriteStage::Row,
        )
        .await
        .expect("mark the item's use");

        let groups = app.state.groups().clone();
        let club = GroupType::new(&name, "Club", GroupVisibility::Private);
        let saving = tokio::spawn(async move { groups.save_type(&club).await });
        // It waits for the writer, and for nothing else.
        loop {
            let waiting: Vec<String> = sqlx::query_scalar(
                "SELECT l.locktype FROM pg_locks l \
                 JOIN pg_database d ON d.oid = l.database AND d.datname = current_database() \
                 WHERE NOT l.granted AND (l.locktype = 'advisory' \
                    OR l.relation = 'item_reference'::regclass)",
            )
            .fetch_all(&app.db)
            .await
            .unwrap();
            assert!(!waiting.iter().any(|l| l == "relation"), "{waiting:?}");
            if waiting.iter().any(|l| l == "advisory") {
                break;
            }
            assert!(!saving.is_finished(), "the type did not wait for the write");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        writer.commit().await.unwrap();
        saving.await.unwrap().expect("save the group type");
        elsewhere.rollback().await.unwrap();
        assert_eq!(public_uses(app, &file).await, 0, "the item is a group");
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
    });
}
