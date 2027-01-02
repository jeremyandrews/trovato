// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and the page type here uses one as the pages that show images do.
#![allow(deprecated)]
//! Media add, edit and delete (BG15 part 9): the forms at
//! `/admin/content/media/add`, `/admin/content/media/{id}/edit` and
//! `/admin/content/media/{id}/delete`, the bulk delete of the library's table,
//! the "used in" list of a media item's page and the count `media_uses`.
//!
//! A media item a published Live item or an open stage revision uses is not
//! deleted, unless a holder of `administer media` forces it; one only an
//! unpublished item uses is deleted after a confirmation that names it. A
//! delete takes the media item's files out of storage and queues their purge.
//!
//! The tests share a site on a scratch database of this binary's own, with
//! `trovato_media`'s types and a page type holding a `File` field; the plan
//! test has a database of its own, seeded and analysed. Every database goes
//! when the process exits; every stored file is removed by the test that made
//! it.
//!
//! Requires Postgres + Redis.

mod common;

use std::sync::OnceLock;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::aggregate::{self, ALL, MEDIA_USES};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateItemType, ItemType, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The page type: one `File` field, and text.
const PAGE: &str = "bg15j_page";

/// What an editor of media holds: the admin pages and every media permission
/// but `administer media`.
const EDITOR: &[&str] = &[
    "access administration pages",
    "access content",
    "access media overview",
    "create media",
    "edit any media",
    "delete any media",
];

// =============================================================================
// The site
// =============================================================================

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
    let db = common::migrated_db::migrated_scratch_db("mediaadmin").await;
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

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn stamp() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

// =============================================================================
// What a test makes
// =============================================================================

/// A stored PNG uploaded by `owner`: its id, name and storage key. Its bytes
/// and row go when the test ends.
async fn upload(app: &'static TestApp, owner: Uuid) -> (Uuid, String, String) {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([200, 30, 30])))
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encode a PNG");
    let filename = format!("bg15j-{}.png", stamp());
    let file = app
        .state
        .files()
        .upload(owner, &filename, "image/png", &png.into_inner())
        .await
        .expect("upload");
    let (id, uri) = (file.id, file.uri.clone());
    let files = app.state.files().clone();
    defer_cleanup(move || async move {
        let _ = files.delete(id).await;
    });
    (id, filename, uri)
}

/// Remove item `id` when the test ends, whatever it became.
fn owned(app: &'static TestApp, id: Uuid) {
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_item_revision WHERE item_id = $1",
            "UPDATE item SET current_revision_id = NULL WHERE id = $1",
            "DELETE FROM item_revision WHERE item_id = $1",
            "DELETE FROM item WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&app.db).await;
        }
    });
}

/// A published image media item named `title` holding a new file: the item and
/// the file's id, name and key.
async fn image(app: &'static TestApp, title: &str) -> (Uuid, (Uuid, String, String)) {
    let file = upload(app, Uuid::nil()).await;
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "image".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({ "file": file.0.to_string(), "alt": "A red square" })),
                stage_id: Some(LIVE_STAGE_ID),
                language: None,
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create the image")
        .id;
    owned(app, item);
    (item, file)
}

/// A page by `author`, published or not, on Live, showing the file `file` when
/// there is one.
async fn page(
    app: &'static TestApp,
    title: &str,
    author: Uuid,
    published: bool,
    file: Option<Uuid>,
) -> Uuid {
    let fields = match file {
        Some(file) => json!({ "field_image": file.to_string(), "field_body": "x" }),
        None => json!({ "field_body": "x" }),
    };
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: PAGE.to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(i16::from(published)),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: None,
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create the page")
        .id;
    owned(app, id);
    id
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

/// A stage of the test's own, removed with what it holds when the test ends.
async fn stage(app: &'static TestApp) -> Uuid {
    let id = common::create_test_stage(app, "bg15j").await;
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_item_revision WHERE stage_id = $1",
            "DELETE FROM item_reference WHERE stage_id = $1",
            "DELETE FROM stage_deletion WHERE stage_id = $1",
            "DELETE FROM url_alias WHERE stage_id = $1",
            "DELETE FROM item WHERE stage_id = $1",
            "DELETE FROM stage_publish WHERE stage_id = $1",
            "DELETE FROM stage_config WHERE tag_id = $1",
            "DELETE FROM category_tag WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&app.db).await;
        }
    });
    id
}

async fn exists(app: &TestApp, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE id = $1)")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn uses(app: &TestApp, media: Uuid) -> i64 {
    aggregate::value(&app.db, MEDIA_USES, &media.to_string(), ALL)
        .await
        .unwrap()
}

// =============================================================================
// Requests
// =============================================================================

struct Answer {
    status: StatusCode,
    page: String,
}

async fn answer(app: &TestApp, request: Request<Body>, cookies: &str) -> Answer {
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Answer {
        status,
        page: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

async fn get(app: &TestApp, path: &str, cookies: &str) -> Answer {
    let request = Request::get(path)
        .header(header::ACCEPT, "text/html")
        .body(Body::empty())
        .unwrap();
    answer(app, request, cookies).await
}

/// A page that must answer 200.
async fn page_at(app: &TestApp, path: &str, cookies: &str) -> String {
    let got = get(app, path, cookies).await;
    assert_eq!(got.status, StatusCode::OK, "{path}: {}", got.page);
    got.page
}

async fn post(app: &TestApp, path: &str, body: String, cookies: &str) -> Answer {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::ACCEPT, "text/html")
        .body(Body::from(body))
        .unwrap();
    answer(app, request, cookies).await
}

/// The form `form_id` of the page at `path` posted back with `more`, each pair
/// encoded.
async fn submit(
    app: &TestApp,
    path: &str,
    form_id: &str,
    more: &[(&str, &str)],
    cookies: &str,
) -> Answer {
    let html = page_at(app, path, cookies).await;
    let mut body = common::form_fields(&html, form_id);
    for (name, value) in more {
        body.push_str(&format!(
            "&{}={}",
            urlencoding::encode(name),
            urlencoding::encode(value)
        ));
    }
    let action = common::form_in(&html, form_id)
        .and_then(|form| form.split("action=\"").nth(1))
        .map(|rest| rest[..rest.find('"').unwrap()].replace("&#x2F;", "/"))
        .expect("the form's action");
    post(app, &action, body, cookies).await
}

fn delete_path(media: Uuid) -> String {
    format!("/admin/content/media/{media}/delete")
}

fn edit_path(media: Uuid) -> String {
    format!("/admin/content/media/{media}/edit")
}

// =============================================================================
// Add and edit
// =============================================================================

/// The chooser lists the image type; its form saves an image with its alt
/// text and its file, and the image is in the library, linked to its own edit
/// form.
#[test]
fn an_image_is_added_through_the_chooser_and_its_form() {
    run_test(async {
        let app = site();
        let (editor, cookies) = common::user_holding(app, "bg15j_add", EDITOR).await;

        let chooser = page_at(app, "/admin/content/media/add", &cookies).await;
        assert!(
            chooser.contains(r#"href="/admin/content/media/add/image""#),
            "the chooser offers the image type: {chooser}"
        );

        let (file, _, _) = upload(app, editor).await;
        let title = format!("bg15j added {}", stamp());
        let file_text = file.to_string();
        let saved = submit(
            app,
            "/admin/content/media/add/image",
            "item_add_image",
            &[
                ("title", &title),
                ("file", &file_text),
                ("alt", "A red square on white"),
                ("status", "1"),
            ],
            &cookies,
        )
        .await;
        assert!(
            saved.status.is_redirection(),
            "the add saves: {} {}",
            saved.status,
            saved.page
        );
        let (id, alt): (Uuid, Option<String>) = sqlx::query_as(
            "SELECT id, COALESCE(fields->'alt'->>'value', fields->>'alt') FROM item WHERE title = $1 AND type = 'image'",
        )
        .bind(&title)
        .fetch_one(&app.db)
        .await
        .expect("the image was saved");
        owned(app, id);
        assert_eq!(alt.as_deref(), Some("A red square on white"));
        let owner: Option<Uuid> =
            sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
                .bind(file)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(owner, Some(id), "the file is the new item's");

        let library = page_at(app, "/admin/content/media?display=table", &cookies).await;
        assert!(library.contains(&title), "the library lists it");
        assert!(
            library
                .replace("&#x2F;", "/")
                .contains(&format!(r#"href="{}""#, edit_path(id))),
            "the library links to the media edit form"
        );
    });
}

/// The edit form of a media item saves its alt text.
#[test]
fn an_images_alt_text_is_edited_on_its_own_form() {
    run_test(async {
        let app = site();
        let (_, cookies) = common::user_holding(app, "bg15j_edit", EDITOR).await;
        let title = format!("bg15j edited {}", stamp());
        let (media, (file, _, _)) = image(app, &title).await;
        let file_text = file.to_string();

        let saved = submit(
            app,
            &edit_path(media),
            "item_edit_image",
            &[
                ("title", &title),
                ("file", &file_text),
                ("alt", "A square, red, small"),
                ("status", "1"),
            ],
            &cookies,
        )
        .await;
        assert!(
            saved.status.is_redirection(),
            "the edit saves: {} {}",
            saved.status,
            saved.page
        );
        let alt: Option<String> = sqlx::query_scalar(
            "SELECT COALESCE(fields->'alt'->>'value', fields->>'alt') FROM item WHERE id = $1",
        )
        .bind(media)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(alt.as_deref(), Some("A square, red, small"));
    });
}

// =============================================================================
// Delete
// =============================================================================

/// A media item a published page uses is refused, and the refusal names the
/// page; the item stays.
#[test]
fn deleting_a_media_item_a_published_page_uses_is_refused() {
    run_test(async {
        let app = site();
        let (_, cookies) = common::user_holding(app, "bg15j_refuse", EDITOR).await;
        let (media, (file, _, _)) = image(app, &format!("bg15j used {}", stamp())).await;
        let using = format!("bg15j showing page {}", stamp());
        page(app, &using, Uuid::nil(), true, Some(file)).await;

        let confirm = page_at(app, &delete_path(media), &cookies).await;
        assert!(confirm.contains(&using), "the refusal names the page");
        assert!(
            !confirm.contains(r#"name="force""#),
            "no force box without administer media"
        );
        // A post past the page, as a stale form would make, is refused too.
        let html = page_at(app, &delete_path(media), &cookies).await;
        let body = common::form_fields(&html, "media_delete_form");
        let refused = post(
            app,
            &delete_path(media),
            format!("{body}&force=1"),
            &cookies,
        )
        .await;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.page);
        assert!(refused.page.contains(&using));
        assert!(exists(app, media).await, "the media item stays");
    });
}

/// A media item an open stage revision uses is refused, and the refusal names
/// the item.
#[test]
fn deleting_a_media_item_an_open_stage_revision_uses_is_refused() {
    run_test(async {
        let app = site();
        let (_, cookies) = common::user_holding(app, "bg15j_staged", EDITOR).await;
        let (media, (file, _, _)) = image(app, &format!("bg15j staged {}", stamp())).await;
        let using = format!("bg15j staged page {}", stamp());
        // Published without the image, so the editor may view it.
        let source = page(app, &using, Uuid::nil(), true, None).await;
        let s = stage(app).await;
        app.state
            .items()
            .update_in_stage(
                source,
                set_fields(json!({ "field_image": file.to_string() })),
                s,
                &admin(),
            )
            .await
            .expect("the stage save")
            .expect("the item");

        let html = page_at(app, &delete_path(media), &cookies).await;
        assert!(html.contains(&using), "the refusal names the item");
        let body = common::form_fields(&html, "media_delete_form");
        let refused = post(app, &delete_path(media), body, &cookies).await;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.page);
        assert!(exists(app, media).await, "the media item stays");
    });
}

/// `administer media` with the force box deletes a used media item, after a
/// confirmation naming its kinds of use; the page that used it still renders,
/// without it.
#[test]
fn administer_media_deletes_a_used_media_item_when_forced() {
    run_test(async {
        let app = site();
        let mut held = EDITOR.to_vec();
        held.push("administer media");
        let (_, cookies) = common::user_holding(app, "bg15j_force", &held).await;
        let (media, (file, filename, _)) = image(app, &format!("bg15j forced {}", stamp())).await;
        let using = format!("bg15j forced page {}", stamp());
        let source = page(app, &using, Uuid::nil(), true, Some(file)).await;
        // Rendered once before, so whatever it caches holds the image.
        let before = page_at(app, &format!("/item/{source}"), &cookies).await;
        assert!(before.contains(&filename), "the page shows the image first");

        let html = page_at(app, &delete_path(media), &cookies).await;
        assert!(html.contains(r#"name="force""#), "the force box: {html}");
        assert!(html.contains(&using));
        // Without the box ticked it is refused.
        let body = common::form_fields(&html, "media_delete_form");
        let refused = post(app, &delete_path(media), body, &cookies).await;
        assert_eq!(refused.status, StatusCode::CONFLICT);
        assert!(exists(app, media).await);

        let forced = submit(
            app,
            &delete_path(media),
            "media_delete_form",
            &[("force", "1")],
            &cookies,
        )
        .await;
        assert!(
            forced.status.is_redirection(),
            "{} {}",
            forced.status,
            forced.page
        );
        assert!(!exists(app, media).await, "the media item is gone");

        let shown = page_at(app, &format!("/item/{source}"), &cookies).await;
        assert!(shown.contains(&using), "the page renders");
        assert!(!shown.contains(&filename), "without the deleted file");
    });
}

/// A media item only an unpublished page uses is deleted after a confirmation
/// that names the page.
#[test]
fn a_media_item_only_an_unpublished_page_uses_deletes_after_naming_it() {
    run_test(async {
        let app = site();
        // The editor's own draft, which they may view.
        let mut held = EDITOR.to_vec();
        held.push("view own unpublished content");
        let (editor, cookies) = common::user_holding(app, "bg15j_draft", &held).await;
        let (media, (file, _, _)) = image(app, &format!("bg15j drafted {}", stamp())).await;
        let using = format!("bg15j draft page {}", stamp());
        page(app, &using, editor, false, Some(file)).await;

        let html = page_at(app, &delete_path(media), &cookies).await;
        assert!(html.contains(&using), "the confirmation names the draft");
        let deleted = submit(app, &delete_path(media), "media_delete_form", &[], &cookies).await;
        assert!(
            deleted.status.is_redirection(),
            "{} {}",
            deleted.status,
            deleted.page
        );
        assert!(!exists(app, media).await);
    });
}

/// Deleting a media item takes its file out of storage and the table, and
/// queues the file's address for the edge purge.
#[test]
fn deleting_removes_the_files_from_storage_and_queues_their_purge() {
    run_test(async {
        let app = site();
        let (_, cookies) = common::user_holding(app, "bg15j_files", EDITOR).await;
        let (media, (file, _, uri)) = image(app, &format!("bg15j stored {}", stamp())).await;
        assert!(app.state.files().storage().exists(&uri).await.unwrap());

        let deleted = submit(app, &delete_path(media), "media_delete_form", &[], &cookies).await;
        assert!(deleted.status.is_redirection(), "{}", deleted.page);
        assert!(!exists(app, media).await);
        assert!(
            !app.state.files().storage().exists(&uri).await.unwrap(),
            "the bytes are gone"
        );
        let row: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM file_managed WHERE id = $1)")
                .bind(file)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(!row, "the file's row is gone");

        // No test of this binary drains the queue, so what the delete queued
        // is still there.
        let tag = trovato_kernel::edge_cache::tags::file_tag(&uri);
        assert!(
            trovato_kernel::edge_cache::tag_pending(&tag),
            "the purge of {tag} is queued"
        );
    });
}

/// Five rows selected on the library's table, two of them used: the
/// confirmation names the two, and the delete takes the three others.
#[test]
fn a_bulk_delete_of_five_with_two_used_deletes_three() {
    run_test(async {
        let app = site();
        let (_, cookies) = common::user_holding(app, "bg15j_bulk", EDITOR).await;
        let tag = stamp();
        let mut media = Vec::new();
        for n in 0..5 {
            media.push(image(app, &format!("bg15j bulk {tag} {n}")).await);
        }
        let users = [
            format!("bg15j bulk user {tag} a"),
            format!("bg15j bulk user {tag} b"),
        ];
        page(app, &users[0], Uuid::nil(), true, Some(media[1].1.0)).await;
        page(app, &users[1], Uuid::nil(), true, Some(media[3].1.0)).await;

        // The rows ticked as a browser ticks them: the table's own checkboxes,
        // which belong to the bulk form by their `form` attribute.
        let library = page_at(app, "/admin/content/media?display=table", &cookies).await;
        let boxes = inputs_named_ids(&library, r#"form="media_bulk_form""#);
        let mut body = common::form_fields(&library, "media_bulk_form");
        for (id, _) in &media {
            assert!(
                boxes.contains(&id.to_string()),
                "the table has a box for {id}"
            );
            body.push_str(&format!("&ids={id}"));
        }
        let confirm = post(app, "/admin/content/media/bulk", body, &cookies).await;
        assert_eq!(confirm.status, StatusCode::OK, "{}", confirm.page);
        for n in [1, 3] {
            assert!(
                confirm.page.contains(&format!("bg15j bulk {tag} {n}")),
                "the confirmation names the used row {n}"
            );
        }
        // The confirmation's own hidden ids, posted back as they are.
        let form = common::form_in(&confirm.page, "media_bulk_delete_form").expect("the form");
        let carried = inputs_named_ids(form, "");
        assert_eq!(
            carried.len(),
            media.len(),
            "the confirmation carries the five"
        );
        let mut body = common::form_fields(&confirm.page, "media_bulk_delete_form");
        for id in &carried {
            body.push_str(&format!("&ids={id}"));
        }
        let done = post(app, "/admin/content/media/bulk/delete", body, &cookies).await;
        assert!(
            done.status.is_redirection(),
            "{} {}",
            done.status,
            done.page
        );
        for (n, (id, _)) in media.iter().enumerate() {
            assert_eq!(
                exists(app, *id).await,
                n == 1 || n == 3,
                "row {n}: only the used rows stay"
            );
        }
    });
}

/// The values of the `<input name="ids">` tags of `html` whose tag carries
/// `marker`.
fn inputs_named_ids(html: &str, marker: &str) -> Vec<String> {
    html.split("<input")
        .skip(1)
        .filter_map(|tag| {
            let tag = &tag[..tag.find('>')?];
            if !tag.contains(r#"name="ids""#) || !tag.contains(marker) {
                return None;
            }
            let start = tag.find(r#"value=""#)? + 7;
            Some(tag[start..start + tag[start..].find('"')?].to_string())
        })
        .collect()
}

// =============================================================================
// Used in, and the count
// =============================================================================

/// The `href` of the first link whose address carries `marker`, as a browser
/// reads it.
fn link_with(page: &str, marker: &str) -> Option<String> {
    let at = page.find(marker)?;
    let start = page[..at].rfind("href=\"")? + 6;
    let end = start + page[start..].find('"')?;
    Some(
        page[start..end]
            .replace("&#x2F;", "/")
            .replace("&amp;", "&"),
    )
}

/// "Used in" pages its rows by cursor, every published page once; a draft the
/// reader may not view is never named, and only `administer media` is told one
/// was left out, beside the count.
#[test]
fn used_in_pages_by_cursor_and_hides_a_draft_the_reader_may_not_view() {
    run_test(async {
        let app = site();
        let (_, reader) = common::user_holding(app, "bg15j_reader", EDITOR).await;
        let mut held = EDITOR.to_vec();
        held.push("administer media");
        let (_, administrator) = common::user_holding(app, "bg15j_counter", &held).await;
        let (author, _) = common::user_holding(app, "bg15j_author", &["access content"]).await;
        let tag = stamp();
        let (media, (file, _, _)) = image(app, &format!("bg15j shown {tag}")).await;
        let per_page = trovato_kernel::content::media_usage::USED_IN_PER_PAGE;
        let published = per_page + 5;
        // First, so its row is on the first page: ids grow with time.
        let draft = format!("bg15j hidden draft {tag}");
        page(app, &draft, author, false, Some(file)).await;
        for n in 0..published {
            page(
                app,
                &format!("bg15j user {tag} {n:03}"),
                author,
                true,
                Some(file),
            )
            .await;
        }
        assert_eq!(uses(app, media).await, published as i64 + 1);

        let mut seen = std::collections::BTreeSet::new();
        let mut at = edit_path(media);
        for walked in 0.. {
            assert!(walked < 5, "the pager never ends");
            let html = page_at(app, &at, &reader).await;
            assert!(!html.contains(&draft), "the draft is never named");
            assert!(!html.contains("Not listed"), "nor counted to the reader");
            let rows = html.matches(&format!("bg15j user {tag} ")).count();
            assert!(rows <= per_page, "a page holds at most {per_page}");
            for n in 0..published {
                if html.contains(&format!("bg15j user {tag} {n:03}")) {
                    assert!(seen.insert(n), "row {n} came twice");
                }
            }
            match link_with(&html, "uses_after=") {
                Some(next) => at = next,
                None => break,
            }
        }
        assert_eq!(seen.len(), published, "every published page once");

        let html = page_at(app, &edit_path(media), &administrator).await;
        assert!(!html.contains(&draft), "the draft is never named");
        assert!(
            html.contains("Not listed: 1"),
            "the count of hidden: {html}"
        );
        assert!(
            html.contains(&format!("Uses: {}", published + 1)),
            "the use count"
        );
    });
}

/// `media_uses` follows a page that adds the media item, a second one, a stage
/// revision, an edit that removes it, a delete and a discard; a rebuild agrees.
#[test]
fn media_uses_follows_adds_and_removals() {
    run_test(async {
        let app = site();
        let tag = stamp();
        let (media, (file, _, _)) = image(app, &format!("bg15j counted {tag}")).await;
        assert_eq!(uses(app, media).await, 0);
        let a = page(
            app,
            &format!("bg15j a {tag}"),
            Uuid::nil(),
            true,
            Some(file),
        )
        .await;
        assert_eq!(uses(app, media).await, 1);
        let b = page(
            app,
            &format!("bg15j b {tag}"),
            Uuid::nil(),
            false,
            Some(file),
        )
        .await;
        assert_eq!(uses(app, media).await, 2);
        let c = page(app, &format!("bg15j c {tag}"), Uuid::nil(), true, None).await;
        let s = stage(app).await;
        app.state
            .items()
            .update_in_stage(
                c,
                set_fields(json!({ "field_image": file.to_string() })),
                s,
                &admin(),
            )
            .await
            .expect("the stage save")
            .expect("the item");
        assert_eq!(uses(app, media).await, 3, "a stage revision's use counts");

        app.state
            .items()
            .update(a, set_fields(json!({ "field_body": "no image" })), &admin())
            .await
            .expect("the edit")
            .expect("the item");
        assert_eq!(uses(app, media).await, 2, "an edit removes a use");
        assert!(app.state.items().delete(b, &admin()).await.unwrap());
        assert_eq!(uses(app, media).await, 1, "a delete removes a use");
        app.stage()
            .discard(s, &admin(), &format!("revision:{c}"))
            .await
            .expect("discard");
        assert_eq!(uses(app, media).await, 0, "a discard removes a use");

        page(
            app,
            &format!("bg15j d {tag}"),
            Uuid::nil(),
            true,
            Some(file),
        )
        .await;
        assert_eq!(uses(app, media).await, 1);
        aggregate::rebuild_key_with(&app.db, MEDIA_USES, &media.to_string(), |_| async {})
            .await
            .expect("the recount");
        assert_eq!(uses(app, media).await, 1, "a rebuild agrees");
    });
}

// =============================================================================
// The plans
// =============================================================================

/// The two checks a delete makes, explained on a table of 115,000 uses of
/// 20,000 media items at production statistics: each is an Index Only Scan
/// under a Limit of 1, for a media item with a few uses, one with 5,000 and
/// one with none.
#[test]
fn the_two_delete_checks_are_index_only_scans_of_limit_one() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("mediaadminplan").await;
        let pool = db.pool();
        let tenant = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        sqlx::query("ALTER TABLE item DISABLE TRIGGER USER")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, item_group_id, tenant_id) \
             SELECT md5('bg15j:' || n)::uuid, 'page', 'seed ' || n, $1, 1, n, n, 0, 0, '{}', \
                    'en', md5('bg15j:' || n)::uuid, $2 \
             FROM generate_series(1, 120000) n",
        )
        .bind(Uuid::nil())
        .bind(tenant)
        .execute(pool)
        .await
        .expect("seed the items");
        // 20,000 media items (1 to 20,000) and 100,000 pages using them: each
        // page uses one on Live, published or not, and every tenth one in a
        // stage too; the second media item is also in 5,000 bodies. Nothing
        // uses the pages.
        sqlx::query(
            "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                         source_live_published, tenant_id) \
             SELECT md5('bg15j:' || (n % 20000 + 1))::uuid, md5('bg15j:' || n)::uuid, \
                    'field_image', $1, n % 2 = 0, $2 \
             FROM generate_series(20001, 120000) n \
             UNION ALL \
             SELECT md5('bg15j:' || (n % 20000 + 1))::uuid, md5('bg15j:' || n)::uuid, \
                    'field_image', md5('bg15j:stage')::uuid, FALSE, $2 \
             FROM generate_series(20001, 120000) n WHERE n % 10 = 0 \
             UNION ALL \
             SELECT md5('bg15j:2')::uuid, md5('bg15j:' || n)::uuid, 'field_body', $1, TRUE, $2 \
             FROM generate_series(20001, 25000) n",
        )
        .bind(LIVE_STAGE_ID)
        .bind(tenant)
        .execute(pool)
        .await
        .expect("seed the uses");
        // The uses written again as frozen rows, in the transaction that
        // empties the table, so every page is all visible from the commit on.
        // `VACUUM` marks none while any other session's snapshot is older
        // than the rows (another test's, on the same server), and the planner
        // then prices a scan of the table below an index only scan.
        let mut tx = pool.begin().await.expect("a transaction");
        let mut rows = Vec::new();
        {
            let mut out = tx
                .copy_out_raw("COPY item_reference TO STDOUT")
                .await
                .expect("copy the uses out");
            while let Some(chunk) = std::future::poll_fn(|cx| out.as_mut().poll_next(cx)).await {
                rows.push(chunk.expect("a chunk of the uses"));
            }
        }
        sqlx::query("TRUNCATE item_reference")
            .execute(&mut *tx)
            .await
            .expect("empty the uses");
        let mut copy = tx
            .copy_in_raw("COPY item_reference FROM STDIN WITH (FREEZE)")
            .await
            .expect("copy the uses in");
        for chunk in rows {
            copy.send(chunk).await.expect("send the uses");
        }
        copy.finish().await.expect("finish the copy");
        tx.commit().await.expect("commit the frozen uses");
        for sql in [
            "ALTER TABLE item_reference SET (autovacuum_enabled = false)",
            "ANALYZE item_reference",
            "ANALYZE item",
        ] {
            sqlx::query(sql).execute(pool).await.expect(sql);
        }
        let (filled, visible): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(DISTINCT (ctid::text::point)[0]) FROM item_reference)::bigint, \
             relallvisible::bigint FROM pg_class WHERE oid = 'item_reference'::regclass",
        )
        .fetch_one(pool)
        .await
        .expect("the visibility of the uses");
        assert!(
            visible >= filled,
            "{visible} of {filled} pages of item_reference are all visible"
        );
        let id_of = async |n: i32| -> Uuid {
            sqlx::query_scalar("SELECT md5('bg15j:' || $1)::uuid")
                .bind(n)
                .fetch_one(pool)
                .await
                .unwrap()
        };
        let (typical, busy, idle) = (id_of(1).await, id_of(2).await, id_of(20001).await);
        use trovato_kernel::content::media_usage::{PUBLISHED_USE_SQL, STAGED_USE_SQL};
        for (name, statement) in [("published", PUBLISHED_USE_SQL), ("staged", STAGED_USE_SQL)] {
            for target in [typical, busy, idle] {
                let explain = format!("EXPLAIN (FORMAT JSON) {statement}");
                let query = sqlx::query_scalar(sqlx::AssertSqlSafe(explain)).bind(target);
                // Only the stage check names the Live stage.
                let query = if name == "staged" {
                    query.bind(LIVE_STAGE_ID)
                } else {
                    query
                };
                let plan: Value = query.fetch_one(pool).await.expect("explain");
                let root = plan[0]["Plan"].clone();
                let mut all = vec![&root];
                let mut i = 0;
                while i < all.len() {
                    if let Some(children) = all[i]["Plans"].as_array() {
                        all.extend(children.iter());
                    }
                    i += 1;
                }
                assert!(
                    all.iter()
                        .any(|n| n["Node Type"] == "Limit" && n["Plan Rows"].as_f64() == Some(1.0)),
                    "{name}: a Limit of 1: {root:#}"
                );
                let scans: Vec<_> = all
                    .iter()
                    .filter(|n| n["Node Type"].as_str().is_some_and(|t| t.contains("Scan")))
                    .collect();
                assert!(!scans.is_empty(), "{name}: {root:#}");
                assert!(
                    scans.iter().all(|n| n["Node Type"] == "Index Only Scan"),
                    "{name}: every scan is an Index Only Scan: {root:#}"
                );
            }
        }
    });
}

// =============================================================================
// Every way in
// =============================================================================

/// The generic delete of an item, its tool and `ItemService::delete_unless_used`
/// refuse a media item a published page or an open stage revision uses,
/// whoever asks: only the media library's delete forces it.
#[test]
fn every_other_delete_of_a_used_media_item_is_refused() {
    use trovato_kernel::content::media_usage::MediaInUse;
    use trovato_kernel::tools::{Channel, Mode, Principal, ToolError};
    run_test(async {
        let app = site();
        let (editor, cookies) = common::user_holding(app, "bg15j_generic", EDITOR).await;
        let editor_ctx =
            UserContext::authenticated(editor, EDITOR.iter().map(|p| p.to_string()).collect());
        let (media, (file, _, _)) = image(app, &format!("bg15j generic {}", stamp())).await;
        page(
            app,
            &format!("bg15j generic page {}", stamp()),
            Uuid::nil(),
            true,
            Some(file),
        )
        .await;

        for who in [&editor_ctx, &admin()] {
            let refused = app.state.items().delete_unless_used(media, who).await;
            assert!(
                refused
                    .as_ref()
                    .err()
                    .is_some_and(|e| e.downcast_ref::<MediaInUse>().is_some()),
                "delete_unless_used: {refused:?}"
            );
        }
        let tool = trovato_kernel::tools::invoke(
            &app.state,
            &Principal::session(editor),
            Channel::Api,
            "item_delete",
            json!({ "id": media }),
            Mode::Execute,
        )
        .await
        .map(|out| out.into_value());
        assert!(
            matches!(tool, Err(ToolError::Conflict { .. })),
            "item_delete: {tool:?}"
        );
        let html = page_at(app, &format!("/item/{media}/delete"), &cookies).await;
        let body = common::form_fields(&html, "item_delete");
        let answered = post(app, &format!("/item/{media}/delete"), body, &cookies).await;
        assert_eq!(answered.status, StatusCode::CONFLICT, "{}", answered.page);
        assert!(exists(app, media).await, "the media item stays");

        // An open stage revision's use is refused the same way.
        let (staged, (file, _, _)) = image(app, &format!("bg15j generic staged {}", stamp())).await;
        let source = page(
            app,
            &format!("bg15j generic src {}", stamp()),
            Uuid::nil(),
            true,
            None,
        )
        .await;
        let s = stage(app).await;
        app.state
            .items()
            .update_in_stage(
                source,
                set_fields(json!({ "field_image": file.to_string() })),
                s,
                &admin(),
            )
            .await
            .expect("the stage save")
            .expect("the item");
        let refused = app
            .state
            .items()
            .delete_unless_used(staged, &editor_ctx)
            .await;
        assert!(
            refused
                .as_ref()
                .err()
                .is_some_and(|e| e.downcast_ref::<MediaInUse>().is_some()),
            "a staged use: {refused:?}"
        );
        assert!(exists(app, staged).await);
    });
}

/// A reference that is being written while the delete runs holds the media
/// item's key: the delete waits for it under the row lock and then sees it, so
/// the media item is refused rather than taken with the new use.
#[test]
fn a_use_written_while_the_delete_runs_refuses_it() {
    use trovato_kernel::content::media_usage::MediaInUse;
    run_test(async {
        let app = site();
        let (media, _) = image(app, &format!("bg15j racing {}", stamp())).await;
        let source = page(
            app,
            &format!("bg15j racing page {}", stamp()),
            Uuid::nil(),
            true,
            None,
        )
        .await;

        // A save that is writing a published use, not yet committed.
        let mut writing = app.db.begin().await.unwrap();
        let writer: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *writing)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                         source_live_published, tenant_id) \
             SELECT $1, $2, 'field_image', $3, TRUE, tenant_id FROM item WHERE id = $2",
        )
        .bind(media)
        .bind(source)
        .bind(LIVE_STAGE_ID)
        .execute(&mut *writing)
        .await
        .unwrap();

        let state = app.state.clone();
        let deleting =
            tokio::spawn(async move { state.items().delete_unless_used(media, &admin()).await });
        // The delete waits on the save: some backend is blocked by the save's
        // own, whichever of the delete's statements it is. Should the delete
        // end first, its outcome below says how.
        let mut waited = 0u32;
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(writer)
            .fetch_one(&app.db)
            .await
            .unwrap();
            if blocked || deleting.is_finished() {
                break;
            }
            waited += 1;
            assert!(waited < 60_000, "the delete never waited on the save");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        writing.commit().await.unwrap();
        let outcome = deleting.await.unwrap();
        assert!(
            outcome
                .as_ref()
                .err()
                .is_some_and(|e| e.downcast_ref::<MediaInUse>().is_some()),
            "{outcome:?}"
        );
        assert!(exists(app, media).await, "the media item stays");
    });
}

/// The media library's delete takes its files' rows with the media item, in its
/// transaction, and queues their bytes for erasure, which keeps them from
/// being served until they are gone: a file storage fails to remove stays
/// queued for the file cleanup.
#[test]
fn a_deleted_media_items_files_wait_in_the_erasure_queue() {
    use trovato_kernel::content::media_usage::MediaDelete;
    run_test(async {
        let app = site();
        let (media, (file, _, uri)) = image(app, &format!("bg15j queued {}", stamp())).await;
        let db = app.db.clone();
        let queued_uri = uri.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM pending_file_erasure WHERE uri = $1")
                .bind(queued_uri)
                .execute(&db)
                .await;
        });
        let item = app
            .state
            .items()
            .load_shown(media)
            .await
            .unwrap()
            .expect("the media item");
        let deleted = app
            .state
            .items()
            .delete_media(&item, &admin(), false, true)
            .await
            .unwrap();
        assert_eq!(deleted, MediaDelete::Deleted(vec![uri.clone()]));
        let row: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM file_managed WHERE id = $1)")
                .bind(file)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(!row, "the file's row went with the media item");
        let queued: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pending_file_erasure WHERE uri = $1)")
                .bind(&uri)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(queued, "its bytes are queued for erasure");
        assert!(
            app.state
                .files()
                .is_other_spelling_of_managed(&uri)
                .await
                .unwrap(),
            "and not served meanwhile"
        );
        assert_eq!(
            app.state
                .files()
                .erase_pending_uris(std::slice::from_ref(&uri))
                .await
                .unwrap(),
            1
        );
        assert!(!app.state.files().storage().exists(&uri).await.unwrap());
    });
}

/// A menu link to a media item's file counts as a use, and its delete takes
/// the use out of the count.
#[test]
fn a_menu_links_delete_takes_its_use_out_of_the_count() {
    use trovato_kernel::models::{CreateMenuLink, MenuLink};
    run_test(async {
        let app = site();
        let (media, (_, _, uri)) = image(app, &format!("bg15j linked {}", stamp())).await;
        // The file's address as a page links it.
        let address = format!("/files/{}", uri.trim_start_matches("local://"));
        let link = MenuLink::create(
            &app.db,
            CreateMenuLink {
                menu_name: Some("main".to_string()),
                path: address,
                title: format!("bg15j link {}", stamp()),
                parent_id: None,
                weight: Some(0),
                hidden: Some(false),
                plugin: None,
                stage_id: Some(LIVE_STAGE_ID),
            },
        )
        .await
        .expect("create the link")
        .id;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            MenuLink::delete(&db, link).await.ok();
        });
        assert_eq!(uses(app, media).await, 1, "the link is a use");
        assert!(MenuLink::delete(&app.db, link).await.unwrap());
        assert_eq!(uses(app, media).await, 0, "its delete is one use less");
    });
}

/// Twenty uses in drafts the reader may not view, then a published one: the
/// first page says only that it shows nothing the reader may view, its next
/// page address names none of the drafts, and the next page shows the
/// published one.
#[test]
fn used_in_never_names_a_hidden_source_in_its_address() {
    run_test(async {
        let app = site();
        let (_, reader) = common::user_holding(app, "bg15j_peek", EDITOR).await;
        let (author, _) = common::user_holding(app, "bg15j_drafter", &["access content"]).await;
        let tag = stamp();
        let (media, (file, _, _)) = image(app, &format!("bg15j peeked {tag}")).await;
        let per_page = trovato_kernel::content::media_usage::USED_IN_PER_PAGE;
        let mut drafts = Vec::new();
        for n in 0..per_page {
            drafts.push(
                page(
                    app,
                    &format!("bg15j peek draft {tag} {n:03}"),
                    author,
                    false,
                    Some(file),
                )
                .await,
            );
        }
        let shown = format!("bg15j peek shown {tag}");
        page(app, &shown, author, true, Some(file)).await;

        let first = page_at(app, &edit_path(media), &reader).await;
        assert!(!first.contains(&shown));
        assert!(
            !first.contains("Nothing you may view uses this media item."),
            "not said of every page: {first}"
        );
        assert!(first.contains("Nothing you may view on this page of uses."));
        let next = link_with(&first, "uses_after=").expect("a next page");
        for draft in &drafts {
            assert!(
                !next.contains(&draft.simple().to_string()) && !next.contains(&draft.to_string()),
                "the address names a hidden draft: {next}"
            );
        }
        let second = page_at(app, &next, &reader).await;
        assert!(second.contains(&shown), "the published use: {second}");
        assert!(link_with(&second, "uses_after=").is_none(), "the last page");
    });
}

/// A holder of `access media overview` and `edit any media`, without the
/// content admin's permissions, follows the library's link to a media item's
/// form and saves it; a failed save shows the uses again; the media address
/// is not a way to any other item's form.
#[test]
fn a_media_editor_edits_from_the_library_without_content_admin_permissions() {
    run_test(async {
        let app = site();
        let held = ["access content", "access media overview", "edit any media"];
        let (_, cookies) = common::user_holding(app, "bg15j_mediaonly", &held).await;
        let tag = stamp();
        let (media, (file, _, _)) = image(app, &format!("bg15j editable {tag}")).await;
        let using = format!("bg15j editable page {tag}");
        let other = page(app, &using, Uuid::nil(), true, Some(file)).await;

        let library = page_at(app, "/admin/content/media?display=table", &cookies).await;
        let href = link_with(&library.replace("&#x2F;", "/"), &format!("{media}/edit"))
            .expect("the library's edit link");
        let html = page_at(app, &href, &cookies).await;
        assert!(html.contains(&using), "its uses");

        let file_text = file.to_string();
        // A title left empty: the form again, with its uses.
        let failed = submit(
            app,
            &href,
            "item_edit_image",
            &[
                ("title", ""),
                ("file", &file_text),
                ("alt", "A red square"),
                ("status", "1"),
            ],
            &cookies,
        )
        .await;
        assert!(!failed.status.is_redirection(), "{}", failed.page);
        assert!(
            failed.page.contains("Used in") && failed.page.contains(&using),
            "{}",
            failed.page
        );

        let renamed = format!("bg15j renamed {tag}");
        let saved = submit(
            app,
            &href,
            "item_edit_image",
            &[
                ("title", &renamed),
                ("file", &file_text),
                ("alt", "A red square"),
                ("status", "1"),
            ],
            &cookies,
        )
        .await;
        assert!(
            saved.status.is_redirection(),
            "{} {}",
            saved.status,
            saved.page
        );
        let title: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(media)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(title, renamed);

        // Not another item's form, by either address.
        assert_eq!(
            get(app, &edit_path(other), &cookies).await.status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get(app, &format!("/admin/content/{other}/edit"), &cookies)
                .await
                .status,
            StatusCode::NOT_FOUND
        );
    });
}

/// The media edit address saves media alone: a post naming a page there is
/// not found, and the page is as it was.
#[test]
fn the_media_edit_address_saves_no_other_item() {
    run_test(async {
        let app = site();
        let title = format!("bg15j untouched {}", stamp());
        let other = page(app, &title, Uuid::nil(), true, None).await;
        let (_, cookies) = common::user_holding(
            app,
            "bg15j_contentadmin",
            &[
                "access administration pages",
                "access content",
                "edit any content",
            ],
        )
        .await;
        let html = page_at(app, &format!("/admin/content/{other}/edit"), &cookies).await;
        let body = format!(
            "{}&title={}",
            common::form_fields(&html, &format!("item_edit_{PAGE}")),
            urlencoding::encode("bg15j changed")
        );
        let answered = post(app, &edit_path(other), body, &cookies).await;
        assert_eq!(answered.status, StatusCode::NOT_FOUND, "{}", answered.page);
        let stored: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(other)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, title);
    });
}
