// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! An image's alternative text lives on its media item (BG15 part 6b), and
//! the two older places, `file_managed.alt_text` and the form on the file's
//! page, are gone; so is `file_reference`, whose files all belong to media
//! items by then.
//!
//! The first half asks a site of its own; the second migrates a scratch
//! database from the release before, seeded with SQL as that release wrote it.
//! Every database is dropped when its test or the process ends, and the stored
//! files are removed by the test that made them.
//!
//! Requires Postgres (a user allowed to create a database) and Redis.

mod common;

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::OnceLock;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use trovato_kernel::models::stage::{CreateStage, LIVE_STAGE_ID, Stage};
use trovato_kernel::models::{CreateItem, CreateItemType, ItemType};
use trovato_kernel::tap::UserContext;
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// The page type: one `File` field, and text.
const PAGE: &str = "bg15gb_page";

/// The site every test of the first half shares.
fn site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    SITE.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_site()))
            .join()
            .expect("the site was not built")
    })
}

async fn build_site() -> TestApp {
    let db = common::migrated_db::migrated_scratch_db("mediaalt").await;
    trovato_kernel::plugin::status::install_plugin(db.pool(), "trovato_media", "1.0.0")
        .await
        .expect("install trovato_media");
    let database_url = db.url();
    db.keep_until_exit().await;
    let app = TestApp::with_config(|config| {
        config.database_url = database_url;
        config.plugins_dirs = vec![common::project_root().join("plugins")];
        common::without_jit(config);
    })
    .await;
    common::ensure_plugin_tables(&app, "trovato_media");
    ItemType::create(
        &app.db,
        CreateItemType {
            type_name: PAGE.to_string(),
            label: "Page".to_string(),
            description: None,
            has_title: Some(true),
            title_label: None,
            plugin: "core".to_string(),
            settings: Some(json!({ "fields": [
                { "field_name": "field_image", "label": "Image", "field_type": "File" },
                { "field_name": "field_body", "label": "Body", "field_type": "TextLong" }
            ] })),
            kind: "content".to_string(),
        },
    )
    .await
    .expect("create the page type");
    app.state.content_types().reload_from_db().await.unwrap();
    app
}

/// A published page showing an image uploaded for it: the file's id and name,
/// the media item it was given, and the page. The stored bytes go when the
/// test ends.
struct Shown {
    file: Uuid,
    filename: String,
    media: Uuid,
    page: Uuid,
}

async fn page_with_image(app: &TestApp) -> Shown {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([30, 30, 200])))
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encode a PNG");
    let filename = format!("bg15gb-{}.png", Uuid::now_v7().simple());
    let file = app
        .state
        .files()
        .upload(Uuid::nil(), &filename, "image/png", &png.into_inner())
        .await
        .expect("upload")
        .id;
    let files = app.state.files().clone();
    defer_cleanup(move || async move {
        let _ = files.delete(file).await;
    });
    let page = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: PAGE.to_string(),
                title: format!("bg15gb {}", Uuid::now_v7().simple()),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({ "field_image": file.to_string() })),
                stage_id: Some(LIVE_STAGE_ID),
                language: None,
                log: None,
            },
            &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
        )
        .await
        .expect("create the page")
        .id;
    let media: Option<Uuid> = sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
        .bind(file)
        .fetch_one(&app.db)
        .await
        .unwrap();
    Shown {
        file,
        filename,
        media: media.expect("the page's save gave the file its media item"),
        page,
    }
}

/// An administrator's cookies.
async fn admin(app: &TestApp) -> String {
    let name = common::username("bg15gb");
    app.create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await
}

async fn get(app: &TestApp, url: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(url).body(Body::empty()).unwrap(), cookies)
        .await;
    answer(response).await
}

async fn post(app: &TestApp, url: &str, cookies: &str, body: String) -> (StatusCode, String) {
    let request = Request::post(url)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    answer(app.request_with_cookies(request, cookies).await).await
}

async fn answer(response: axum::response::Response) -> (StatusCode, String) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Save `alt` through the media item's own edit form, as a person does.
async fn save_alt(app: &TestApp, cookies: &str, media: Uuid, alt: &str) {
    let url = format!("/item/{media}/edit");
    let (status, page) = get(app, &url, cookies).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let field =
        |name| urlencoding::encode(&common::input_value_in(&page, name).unwrap()).into_owned();
    let body = format!(
        "_token={}&_form_build_id={}&title={}&file={}&alt={}&_status_rendered=1",
        field("_token"),
        field("_form_build_id"),
        field("title"),
        field("file"),
        urlencoding::encode(alt),
    );
    let (status, page) = post(app, &url, cookies, body).await;
    assert!(status.is_redirection(), "{status}: {page}");
}

/// The card of the media item `media` on `/admin/content/media`, as a grid:
/// the pages are followed by their "next" link until one lists it, so media of
/// other tests, newer or not, never hide it.
async fn card(app: &TestApp, cookies: &str, media: Uuid) -> String {
    let row = format!("id=\"row-{media}\"");
    let mut at = "/admin/content/media?display=grid".to_string();
    loop {
        let (status, page) = get(app, &at, cookies).await;
        assert_eq!(status, StatusCode::OK, "{at}");
        let page = page.replace("&#x2F;", "/");
        if let Some(name) = page.find(&row) {
            let start = page[..name].rfind("<li class=\"media-card\">").unwrap();
            let end = name + page[name..].find("</li>").unwrap();
            return page[start..end].to_string();
        }
        let next = page
            .find("rel=\"next\"")
            .unwrap_or_else(|| panic!("the media item is on no page: {page}"));
        let tag = &page[page[..next].rfind("<a ").unwrap()..next];
        let href = tag.split("href=\"").nth(1).expect("the link's address");
        at = href[..href.find('"').unwrap()].replace("&amp;", "&");
    }
}

/// `/admin/content/media` shows each media item and its alternative text, and
/// links to where the media item is edited. What is saved there is what the
/// list and the page showing the image say.
#[test]
fn alt_text_saved_on_the_media_item_shows_in_the_library_and_on_the_page() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let shown = page_with_image(app).await;
        let edit = format!("href=\"/admin/content/media/{}/edit\"", shown.media);

        let listed = card(app, &cookies, shown.media).await;
        assert!(listed.contains(&edit), "{listed}");
        assert!(listed.contains("No alt text"), "{listed}");

        save_alt(app, &cookies, shown.media, "Boats at \"dawn\"").await;
        let listed = card(app, &cookies, shown.media).await;
        assert!(listed.contains("Boats at &quot;dawn&quot;"), "{listed}");
        assert!(!listed.contains("No alt text"), "{listed}");
        let (_, page) = get(app, &format!("/item/{}", shown.page), "").await;
        assert!(page.contains("alt=\"Boats at &quot;dawn&quot;\""), "{page}");

        // The title is the media item's own, not the file's name.
        sqlx::query("UPDATE item SET title = 'Harbour morning' WHERE id = $1")
            .bind(shown.media)
            .execute(&app.db)
            .await
            .unwrap();
        let listed = card(app, &cookies, shown.media).await;
        assert!(listed.contains("Harbour morning"), "{listed}");
    });
}

/// The form on the file's page is gone, with the address it posted to: the
/// page shows the text and links to the media item's form.
#[test]
fn the_old_alt_text_form_is_gone() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let shown = page_with_image(app).await;
        save_alt(app, &cookies, shown.media, "A blue square").await;
        let url = format!("/admin/content/files/{}", shown.file);
        let (status, page) = get(app, &url, &cookies).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!page.contains("file_alt_text_form"), "{page}");
        assert!(!page.contains("/alt-text"), "{page}");
        assert!(page.contains("alt=\"A blue square\""), "{page}");
        let page = page.replace("&#x2F;", "/");
        assert!(
            page.contains(&format!(
                "href=\"/admin/content/media/{}/edit\"",
                shown.media
            )),
            "{page}"
        );
        let (status, _) = post(
            app,
            &format!("{url}/alt-text"),
            &cookies,
            "alt_text=nope".to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    });
}

/// The accessibility report names an image whose media item has no text and
/// links to the media item's form; one marked decorative has its answer.
#[test]
fn the_accessibility_report_links_to_the_media_item() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let (missing, decorative) = (page_with_image(app).await, page_with_image(app).await);
        sqlx::query("UPDATE item SET fields = fields || '{\"decorative\": true}' WHERE id = $1")
            .bind(decorative.media)
            .execute(&app.db)
            .await
            .unwrap();
        let (status, page) = get(app, "/admin/reports/accessibility", &cookies).await;
        assert_eq!(status, StatusCode::OK);
        let page = page.replace("&#x2F;", "/");
        assert!(
            page.contains(&format!(
                "href=\"/admin/content/media/{}/edit\"",
                missing.media
            )),
            "{page}"
        );
        assert!(!page.contains(&decorative.filename), "{page}");
    });
}

// =============================================================================
// The upgrade
// =============================================================================

/// What the migration's file name holds, after the version.
const DROP: &str = "incompatible_drop_file_reference";
const LIVE: Uuid = LIVE_STAGE_ID;

/// The kernel's migrations, those that sort before the drop alone when
/// `before`.
async fn migrations(before: bool) -> Migrator {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrator = Migrator::new(dir.as_path()).await.unwrap();
    if before {
        let first = migrator
            .migrations
            .iter()
            .find(|m| m.description.replace(' ', "_").contains(DROP))
            .map(|m| m.version)
            .expect("the migration that drops file_reference");
        migrator.migrations = Cow::Owned(
            migrator
                .migrations
                .iter()
                .filter(|m| m.version < first)
                .cloned()
                .collect(),
        );
    }
    migrator
}

/// A database as the release before left it, with the default media types.
async fn before_the_drop(label: &str) -> ScratchDb {
    trovato_test_utils::env::load_dotenv();
    let db = ScratchDb::create(label).await;
    let pool = db.pool();
    migrations(true).await.run(pool).await.unwrap();
    for file in ["005_media_types.sql", "006_image_alt_text_rule.sql"] {
        let path = common::project_root()
            .join("plugins/trovato_media/migrations")
            .join(file);
        sqlx::raw_sql(sqlx::AssertSqlSafe(std::fs::read_to_string(&path).unwrap()))
            .execute(pool)
            .await
            .unwrap_or_else(|e| panic!("{file}: {e}"));
    }
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ('bg15gb_page', 'Page', '', true, 'Title', 'core', $1)",
    )
    .bind(json!({ "fields": [
        { "field_name": "field_image", "field_type": "File", "label": "Image" },
        { "field_name": "field_body", "field_type": "TextLong", "label": "Body" }
    ] }))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind) \
         VALUES ('media', 'Media', '', true, 'Title', 'trovato_media', $1, 'media')",
    )
    .bind(json!({ "fields": [
        { "field_name": "field_file", "field_type": "File", "label": "File" },
        { "field_name": "field_alt_text", "field_type": { "Text": { "max_length": null } }, "label": "Alt" },
        { "field_name": "decorative", "field_type": "Boolean", "label": "Decorative" }
    ], "media": { "source": "file", "source_field": "field_file" } }))
    .execute(pool)
    .await
    .unwrap();
    db
}

async fn old_file(pool: &PgPool, name: &str, mime: &str, status: i16, alt: Option<&str>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
                                   created, changed, alt_text) \
         VALUES ($1, $2, $3, 'local://2026/12/' || $3, $4, 12, $5, 1000, 2000, $6)",
    )
    .bind(id)
    .bind(Uuid::nil())
    .bind(name)
    .bind(mime)
    .bind(status)
    .bind(alt)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// An item with one revision, using `files` as `file_reference` says.
async fn old_item(
    pool: &PgPool,
    item_type: &str,
    status: i16,
    fields: Value,
    files: &[Uuid],
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, item_group_id) \
         VALUES ($1, $2, 'Seeded', $3, $4, 1, 1, $5, $1)",
    )
    .bind(id)
    .bind(item_type)
    .bind(Uuid::nil())
    .bind(status)
    .bind(&fields)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "WITH rev AS (INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
             VALUES (gen_random_uuid(), $1, $2, 'Seeded', $3, $4, 1, 'seeded') RETURNING id) \
         UPDATE item SET current_revision_id = (SELECT id FROM rev) WHERE id = $1",
    )
    .bind(id)
    .bind(Uuid::nil())
    .bind(status)
    .bind(&fields)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO file_reference (file_id, item_id, tenant_id) \
         SELECT f, i.id, i.tenant_id FROM unnest($1::uuid[]) AS t(f), item i WHERE i.id = $2",
    )
    .bind(files)
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn fields_of(pool: &PgPool, item: Uuid) -> Value {
    sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
        .bind(item)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// `(media item, its type, status, fields)` of the owner of `file`.
async fn owner(pool: &PgPool, file: Uuid) -> Option<(Uuid, String, i16, Value)> {
    sqlx::query_as(
        "SELECT i.id, i.type, i.status, i.fields FROM file_managed f JOIN item i ON i.id = f.media_id \
         WHERE f.id = $1",
    )
    .bind(file)
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// `(source, field, stage, published)` of each use of the media item `target`.
async fn uses(pool: &PgPool, target: Uuid) -> Vec<(Uuid, String, Uuid, bool)> {
    sqlx::query_as(
        "SELECT source_id, field, stage_id, source_live_published FROM item_reference \
         WHERE target_id = $1 ORDER BY source_id, field, stage_id",
    )
    .bind(target)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The upgrade gives every permanent file still without one a media item with
/// the file's words, and records who uses it: the page holding it in text, the
/// page holding it in a field, and a stage's version of a page. A temporary
/// upload stays as it is.
#[tokio::test]
async fn the_upgrade_gives_every_permanent_file_a_media_item_and_its_uses() {
    let db = before_the_drop("bg15gb_owners").await;
    let pool = db.pool();
    let embedded = old_file(pool, "embedded.png", "image/png", 1, Some("In the text")).await;
    let page = old_item(
        pool,
        PAGE,
        1,
        json!({ "field_body": "See <img src=\"/files/2026/12/embedded.png\">" }),
        &[embedded],
    )
    .await;
    let attached = old_file(pool, "attached.pdf", "application/pdf", 1, None).await;
    let draft = old_item(
        pool,
        PAGE,
        0,
        json!({ "field_image": attached.to_string() }),
        &[attached],
    )
    .await;
    let staged = old_file(pool, "staged.png", "image/png", 1, Some("")).await;
    let stage = Stage::create(
        pool,
        CreateStage {
            label: "bg15gb".to_string(),
            machine_name: "bg15gb".to_string(),
            description: None,
            visibility: None,
            is_default: None,
            weight: None,
        },
    )
    .await
    .expect("create a stage")
    .id;
    sqlx::query(
        "WITH rev AS (INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
             VALUES (gen_random_uuid(), $1, $2, 'Seeded', 1, $3, 2, 'staged') RETURNING id) \
         INSERT INTO stage_item_revision (stage_id, item_id, revision_id, staged_at) \
         SELECT $4, $1, id, 1 FROM rev",
    )
    .bind(page)
    .bind(Uuid::nil())
    .bind(json!({ "field_body": "local://2026/12/staged.png" }))
    .bind(stage)
    .execute(pool)
    .await
    .unwrap();
    let unused = old_file(pool, "unused.mp4", "video/mp4", 1, None).await;
    let temporary = old_file(pool, "temporary.png", "image/png", 0, None).await;

    migrations(false).await.run(pool).await.expect("upgrade");

    let (media, kind, status, fields) = owner(pool, embedded).await.expect("a media item");
    assert_eq!((kind.as_str(), status), ("image", 1));
    assert_eq!(fields["file"], json!(embedded.to_string()));
    assert_eq!(fields["alt"], json!("In the text"));
    assert_eq!(
        uses(pool, media).await,
        [(page, "field_body".to_string(), LIVE, true)]
    );
    let (media, kind, ..) = owner(pool, attached).await.expect("a media item");
    assert_eq!(kind, "document");
    assert_eq!(
        uses(pool, media).await,
        [(draft, "field_image".to_string(), LIVE, false)]
    );
    let (media, _, status, fields) = owner(pool, staged).await.expect("a media item");
    assert_eq!(fields["decorative"], json!(true));
    assert_eq!(status, 0, "an image with no words is not published");
    assert_eq!(
        uses(pool, media).await,
        [(page, "field_body".to_string(), stage, false)]
    );
    let (media, kind, ..) = owner(pool, unused).await.expect("a media item");
    assert_eq!(kind, "video");
    assert!(uses(pool, media).await.is_empty());
    assert!(owner(pool, temporary).await.is_none(), "an upload in hand");
    let revisions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM item i JOIN item_revision r ON r.id = i.current_revision_id \
         AND r.fields = i.fields WHERE i.id = $1",
    )
    .bind(media)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(revisions, 1, "with its first revision");
}

/// The upgrade copies a file's words to its media item, in a new revision,
/// where the media item has none of its own, and nowhere else.
#[tokio::test]
async fn the_upgrade_copies_alt_text_a_media_item_lacks() {
    let db = before_the_drop("bg15gb_alt").await;
    let pool = db.pool();
    let mut media = Vec::new();
    for (name, item_type, alt, mut fields) in [
        ("a.png", "image", Some("From the file"), json!({})),
        (
            "b.png",
            "image",
            Some("From the file"),
            json!({ "alt": "Its own" }),
        ),
        (
            "c.png",
            "image",
            Some("From the file"),
            json!({ "decorative": true }),
        ),
        ("d.png", "image", Some(""), json!({})),
        ("e.png", "image", None, json!({})),
        (
            "f.png",
            "media",
            Some("From the file"),
            json!({ "field_alt_text": " " }),
        ),
        (
            "g.png",
            "media",
            Some("From the file"),
            json!({ "field_alt_text": { "value": "Its own" } }),
        ),
    ] {
        let file = old_file(pool, name, "image/png", 1, alt).await;
        let field = if item_type == "image" {
            "file"
        } else {
            "field_file"
        };
        fields[field] = json!(file.to_string());
        let item = old_item(pool, item_type, 0, fields, &[file]).await;
        sqlx::query("UPDATE file_managed SET media_id = $1 WHERE id = $2")
            .bind(item)
            .bind(file)
            .execute(pool)
            .await
            .unwrap();
        media.push(item);
    }
    // A document's file may carry words too: its type has no field for them.
    let pdf = old_file(pool, "h.pdf", "application/pdf", 1, Some("A chart")).await;
    let document = old_item(
        pool,
        "document",
        1,
        json!({ "file": pdf.to_string() }),
        &[pdf],
    )
    .await;
    sqlx::query("UPDATE file_managed SET media_id = $1 WHERE id = $2")
        .bind(document)
        .bind(pdf)
        .execute(pool)
        .await
        .unwrap();

    migrations(false).await.run(pool).await.expect("upgrade");

    let mut found = Vec::new();
    for item in &media {
        let fields = fields_of(pool, *item).await;
        let revisions: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item_revision WHERE item_id = $1")
                .bind(item)
                .fetch_one(pool)
                .await
                .unwrap();
        let current: Value = sqlx::query_scalar(
            "SELECT r.fields FROM item i JOIN item_revision r ON r.id = i.current_revision_id \
             WHERE i.id = $1",
        )
        .bind(item)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(current, fields, "the current revision is the row's");
        found.push((
            fields.get("alt").cloned().unwrap_or_default(),
            fields.get("field_alt_text").cloned().unwrap_or_default(),
            fields.get("decorative").cloned().unwrap_or_default(),
            revisions,
        ));
    }
    let null = Value::Null;
    assert_eq!(
        found,
        [
            (json!("From the file"), null.clone(), null.clone(), 2),
            (json!("Its own"), null.clone(), null.clone(), 1),
            (null.clone(), null.clone(), json!(true), 1),
            (null.clone(), null.clone(), json!(true), 2),
            (null.clone(), null.clone(), null.clone(), 1),
            (null.clone(), json!("From the file"), null.clone(), 2),
            (null.clone(), json!({ "value": "Its own" }), null, 1),
        ]
    );
    assert_eq!(
        fields_of(pool, document).await,
        json!({ "file": pdf.to_string() })
    );
}

/// After the upgrade neither the table nor the column exists, and a database
/// that had no file has gained no media type.
#[tokio::test]
async fn the_upgrade_drops_file_reference_and_the_files_alt_text() {
    let db = common::migrated_db::migrated_scratch_db("bg15gb_drops").await;
    let left: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name = 'file_reference' \
         UNION ALL \
         SELECT table_name || '.' || column_name FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = 'file_managed' AND column_name = 'alt_text' \
         UNION ALL \
         SELECT type FROM item_type WHERE kind = 'media'",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert!(left.is_empty(), "{left:?}");
}
