// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Files are served by the rule of the media item they belong to (BG15 part
//! 6a).
//!
//! [`TABLE`] is the record: for each file and viewer, the status and
//! `Cache-Control` the kernel answered before the change, taken from it by
//! this test's first commit, and the statements of a request. Those are the
//! answers after the change too. A cell the earlier rule got wrong holds both
//! answers, the wrong one and the right one, and says why.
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

/// Whether the kernel under test serves files by their media item. `false` is
/// the kernel the table was recorded on, which gives each corrected cell its
/// wrong answer.
const BY_MEDIA_ITEM: bool = true;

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
                             "cardinality": -1 });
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

/// Upload an image as `owner`; its bytes go when the test ends.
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
    let (files, id) = (app.state.files().clone(), up.id);
    defer_cleanup(move || async move {
        let _ = files.delete(id).await;
    });
    Uploaded {
        id,
        path: up.uri.strip_prefix("local://").unwrap().to_string(),
    }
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
/// the file's owner when it had none, and its use in `file_reference`.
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
    file_reference(app, file, item).await;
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

/// Record that `item` uses `file` in the index the earlier rule read.
async fn file_reference(app: &TestApp, file: &Uploaded, item: Uuid) {
    sqlx::query(
        "INSERT INTO file_reference (file_id, item_id, tenant_id) \
         SELECT $1, id, tenant_id FROM item WHERE id = $2 ON CONFLICT DO NOTHING",
    )
    .bind(file.id)
    .bind(item)
    .execute(&app.db)
    .await
    .unwrap();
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
enum Answer {
    /// 200, and any cache may keep it.
    Public,
    /// 200, and no cache may.
    Private,
    /// 404.
    Hidden,
    /// The first answer was wrong and the second is right: a file the files
    /// move left out of its readers' reach (fact 6 of BG15ga).
    Wrong(Seen, Seen),
    /// The first answer was right for the rule that was, and the second is the
    /// media view rule's: the media item's author, and those who see every
    /// media item of the site, open its file whoever uses it.
    Opened(Seen, Seen),
}

/// An answer inside [`Answer::Wrong`] and [`Answer::Opened`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Public,
    Private,
    Hidden,
}

use Answer::{Hidden as N, Private as S, Public as P};

impl Answer {
    /// What the kernel under test answers.
    fn expected(self) -> Seen {
        match self {
            Self::Public => Seen::Public,
            Self::Private => Seen::Private,
            Self::Hidden => Seen::Hidden,
            Self::Wrong(before, after) | Self::Opened(before, after) => {
                if BY_MEDIA_ITEM {
                    after
                } else {
                    before
                }
            }
        }
    }
}

const WRONG: Answer = Answer::Wrong(Seen::Hidden, Seen::Private);
const OPENED: Answer = Answer::Opened(Seen::Hidden, Seen::Private);
const LOST: Answer = Answer::Wrong(Seen::Hidden, Seen::Public);
const SHUT: Answer = Answer::Wrong(Seen::Private, Seen::Public);

/// `(file, answer for each of VIEWERS)`.
#[rustfmt::skip]
const TABLE: [(&str, [Answer; 9]); 13] = [
    // file                             anon rdr  upl     auth edit memb stag file over
    ("on a published page",            [P,   P,   P,      P,   P,   P,   P,   P,   P]),
    ("on a draft",                     [N,   N,   OPENED, S,   S,   N,   S,   S,   OPENED]),
    ("on a private group's post",      [N,   N,   OPENED, N,   N,   S,   N,   S,   OPENED]),
    ("on a group's and a public post", [P,   P,   P,      P,   P,   P,   P,   P,   P]),
    ("on an internal stage",           [N,   N,   OPENED, N,   S,   N,   S,   S,   OPENED]),
    ("in no item, uploaded",           [N,   N,   S,      N,   N,   N,   N,   S,   N]),
    ("in a published page's text",     [P,   P,   P,      P,   P,   P,   P,   P,   P]),
    ("in a draft's text",              [N,   N,   N,      S,   S,   N,   S,   S,   N]),
    ("of an old media item on a page", [P,   P,   P,      P,   P,   P,   P,   P,   P]),
    ("of an old media item nothing uses",
                                       [N,   N,   WRONG,  N,   N,   N,   N,   S,   OPENED]),
    ("of an old media item, page saved",
                                       [LOST, LOST, LOST,   LOST,LOST,LOST,LOST,SHUT,LOST]),
    ("of an old media item, new page",
                                       [LOST, LOST, LOST,   LOST,LOST,LOST,LOST,SHUT,LOST]),
    ("in a group post's text",         [N,   N,   N,      N,   N,   S,   N,   S,   N]),
];

/// The statements of one request for the file (its image derivative takes the
/// same), once the caches a visit fills are warm: the file, then `(anonymous,
/// reader)` as recorded and as they are now.
/// A signed in viewer's answer is checked again for an anonymous visitor, to
/// say whether a shared cache may keep it.
///
/// A group's post takes one statement fewer for each viewer asked about: the
/// viewer's standing in the group was read by a statement of its own, and is
/// read inside the one that decides now.
const STATEMENTS: [(&str, (u32, u32), (u32, u32)); 6] = [
    ("on a published page", (3, 6), (3, 6)),
    ("on a draft", (3, 4), (3, 4)),
    ("on a private group's post", (4, 5), (3, 4)),
    ("on a group's and a public post", (4, 8), (3, 6)),
    ("in no item, uploaded", (2, 3), (2, 3)),
    ("in a published page's text", (3, 6), (3, 6)),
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

    // Placed by its address after the move: permanent, and no media item's.
    let file = upload(app, uploader).await;
    create(app, PAGE, author, true, live, embeds(&file)).await;
    assert_eq!(owner_of(app, &file).await, None, "text gives no owner");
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

    // An upgraded site: the page's use of the file is in `file_reference`.
    let file = upload(app, uploader).await;
    let media = old_media(app, uploader, &file).await;
    let page = create(app, PAGE, author, true, live, shows_media(media)).await;
    file_reference(app, &file, page).await;
    files.insert("of an old media item on a page", file);

    let file = upload(app, uploader).await;
    old_media(app, uploader, &file).await;
    files.insert("of an old media item nothing uses", file);

    let file = upload(app, uploader).await;
    let media = old_media(app, uploader, &file).await;
    let page = create(app, PAGE, author, true, live, shows_media(media)).await;
    file_reference(app, &file, page).await;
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
                    (got != Ok(answer.expected())).then(|| {
                        format!("{name}, {viewer:?}: {got:?}, expected {answer:?} ({url})")
                    })
                };
                asked.spawn(ask);
            }
            wrong.extend(asked.join_all().await.into_iter().flatten());
        }
    }
    for (name, recorded, now) in STATEMENTS {
        let (anonymous, reader) = if BY_MEDIA_ITEM { now } else { recorded };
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
/// picture to a visitor after the page is saved, though the save dropped the
/// row the upgrade wrote.
#[test]
fn a_saved_page_still_shows_the_file_of_an_old_media_item() {
    run_test(async {
        let app = plain_site();
        let uploader = account(app).await;
        let file = upload(app, uploader).await;
        let media = old_media(app, uploader, &file).await;
        let page = create(app, PAGE, uploader, true, LIVE_STAGE_ID, shows_media(media)).await;
        file_reference(app, &file, page).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK, "as upgraded");
        save(app, page, shows_media(media)).await;
        assert_eq!(visited(app, &file).await, StatusCode::OK, "after the save");
    });
}

/// A page made after the upgrade, which never had that row, shows it too.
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
                    sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
                        .bind(page)
                        .bind(&fields)
                        .execute(&app.db)
                        .await
                        .unwrap();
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
    });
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
        sqlx::query("UPDATE file_managed SET media_stage_id = $2 WHERE id = $1")
            .bind(file.id)
            .bind(stage)
            .execute(&app.db)
            .await
            .expect("file_managed has a stage column");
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
        app.state
            .items()
            .update_in_stage(
                page,
                UpdateItem {
                    fields: Some(shows(&file)),
                    ..no_change()
                },
                stage,
                &admin(),
            )
            .await
            .expect("save in the stage");
        assert!(served(app, &file, &editor).await, "a reader of the stage");
        assert_eq!(visited(app, &file).await, StatusCode::NOT_FOUND);
        assert!(!served(app, &file, &signed_in(uploader, &[])).await);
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
async fn many_uses(app: &TestApp, media: Uuid, item_type: &str, count: i32) -> String {
    let marker = Uuid::now_v7().simple().to_string();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                           sticky, fields, language, item_group_id) \
         SELECT md5($1 || n)::uuid, $2, $1, $3, 0, n, n, 0, 0, '{}', 'en', md5($1 || n)::uuid \
         FROM generate_series(1, $4) n",
    )
    .bind(&marker)
    .bind(item_type)
    .bind(Uuid::nil())
    .bind(count)
    .execute(&app.db)
    .await
    .expect("seed the items");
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

/// 10,000 drafts and one published page use a media item, in a table the
/// planner believes holds ten million rows: the published use is found by the
/// index of published uses.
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
        for sql in [
            "ALTER TABLE item_reference SET (autovacuum_enabled = false)",
            "ALTER TABLE item SET (autovacuum_enabled = false)",
            // Of a site whose media items are used five times each on average.
            "ALTER TABLE item_reference ALTER COLUMN target_id SET (n_distinct = -0.2)",
            "ANALYZE item_reference",
            "ANALYZE item",
            "UPDATE pg_class SET reltuples = reltuples * 1000 WHERE oid IN \
             ('item_reference'::regclass, 'item_reference_pkey'::regclass, \
              'item_reference_source'::regclass, 'item_reference_published'::regclass)",
            "UPDATE pg_class SET reltuples = reltuples * 100 WHERE oid IN \
             ('item'::regclass, 'item_pkey'::regclass)",
            "UPDATE pg_class SET reltuples = 100000, relpages = 1 \
             WHERE oid = 'file_managed'::regclass",
            "UPDATE pg_class SET reltuples = 100000, relpages = 1 \
             WHERE oid = 'file_managed_pkey'::regclass",
        ] {
            sqlx::query(sql).execute(&app.db).await.expect(sql);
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
                sqlx::query(table).execute(&app.db).await.expect(table);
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
            assert!(
                statements.iter().any(|s| s.contains("item_reference")),
                "decided from the media item's uses: {statements:#?}"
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
        }
    });
}

/// Unpublishing a media item, deleting it, and erasing its author each queue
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
