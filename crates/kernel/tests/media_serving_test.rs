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
use std::sync::OnceLock;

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
const BY_MEDIA_ITEM: bool = false;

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
        use tracing_subscriber::layer::SubscriberExt;
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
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
        voter.is_some(),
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
/// same), once the caches a visit fills are warm: `(file, anonymous, reader)`.
/// A signed in viewer's answer is checked again for an anonymous visitor, to
/// say whether a shared cache may keep it.
const STATEMENTS: [(&str, u32, u32); 6] = [
    ("on a published page", 3, 6),
    ("on a draft", 3, 4),
    ("on a private group's post", 4, 5),
    ("on a group's and a public post", 4, 8),
    ("in no item, uploaded", 2, 3),
    ("in a published page's text", 3, 6),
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

async fn the_table_holds(app: &TestApp) {
    let people = people(app).await;
    let files = files(app, &people).await;
    let mut wrong = Vec::new();
    for (name, answers) in TABLE {
        let file = &files[name];
        for (viewer, answer) in VIEWERS.into_iter().zip(answers) {
            let cookies = &people[&viewer].1;
            for (url, public) in [
                (file.url(), FILE_CACHE),
                (file.derivative(), DERIVATIVE_CACHE),
            ] {
                let (status, cache, _) = ask(app, &url, cookies).await;
                let got = seen(status, &cache, public);
                if got != Ok(answer.expected()) {
                    wrong.push(format!(
                        "{name}, {viewer:?}: {got:?}, expected {answer:?} ({url})"
                    ));
                }
            }
        }
    }
    for (name, anonymous, reader) in STATEMENTS {
        for (viewer, expected) in [(Viewer::Anonymous, anonymous), (Viewer::Reader, reader)] {
            for url in [files[name].url(), files[name].derivative()] {
                // The fewest of a few: another process on the same Redis may
                // empty the caches between two requests.
                let mut fewest = u32::MAX;
                for _ in 0..6 {
                    fewest = fewest.min(ask(app, &url, &people[&viewer].1).await.2);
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
