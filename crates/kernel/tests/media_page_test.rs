#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]
//! A media item's page shows its image, never the alt text as words (B498).
//!
//! The `trovato_media` plugin stores a `full` lens for `media`
//! (`004_media_full_lens.sql`). These tests install that very migration for a
//! type shaped like `media` and read what an anonymous visitor sees:
//!
//! - the image's `alt` is the item's alt text, else the file's, else empty, and
//!   the alt text and the field labels are nowhere in the page's words;
//! - the caption (through its text format) and the credit sit in one
//!   `<figcaption>`, and with neither there is none;
//! - a file that is not an image is a link with its filename and size;
//! - a page that references the media item carries its `caption` and `credit`,
//!   and the stock record reference template prints them in a `<figcaption>`.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

const STOCK_LENS: &str =
    include_str!("../../../plugins/trovato_media/migrations/004_media_full_lens.sql");

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn small_png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([x as u8 * 30, y as u8 * 30, 90]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn small_pdf() -> Vec<u8> {
    b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n".to_vec()
}

/// Create the type `name` with `fields`, removed with its items when the test
/// ends (the items first: a type cannot go while items of it exist).
async fn put_type(app: &TestApp, name: &str, fields: &[FieldDefinition]) {
    app.cleanup_content_type_on_exit(name);
    let pool = app.db.clone();
    let item_type = name.to_string();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&item_type)
            .execute(&pool)
            .await;
    });
    let settings = serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() });
    app.state
        .content_types()
        .replace(name, "Media page probe", None, settings)
        .await
        .expect("create the content type");
}

/// A type with the fields `trovato_media` declares, and the plugin's own
/// stored `full` lens for it.
async fn put_media_type(app: &TestApp, name: &str) {
    put_type(
        app,
        name,
        &[
            FieldDefinition::new("field_file", FieldType::File).label("File"),
            FieldDefinition::new("field_alt_text", FieldType::Text { max_length: None })
                .label("Alt Text"),
            FieldDefinition::new("field_caption", FieldType::TextLong).label("Caption"),
            FieldDefinition::new("field_credit", FieldType::Text { max_length: None })
                .label("Credit"),
        ],
    )
    .await;
    // A reload replaces the whole registry with what it read, so two tests
    // installing at once must not interleave an install with a reload.
    static RELOAD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _reloading = RELOAD.lock().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(
        STOCK_LENS.replace("'media'", &format!("'{name}'")),
    ))
    .execute(&app.db)
    .await
    .expect("install the media plugin's lens");
    let pool = app.db.clone();
    let item_type = name.to_string();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM lens_config WHERE item_type = $1")
            .bind(&item_type)
            .execute(&pool)
            .await;
    });
    trovato_kernel::display::store::reload(&app.db)
        .await
        .expect("reload the lenses");
}

/// Upload a file owned by `Uuid::nil()`, removed when the test ends.
async fn upload(app: &TestApp, filename: &str, mime: &str, data: &[u8]) -> Uuid {
    let up = app
        .state
        .files()
        .upload(Uuid::nil(), filename, mime, data)
        .await
        .expect("upload");
    let files = app.state.files().clone();
    let id = up.id;
    common::defer_cleanup(move || async move {
        let _ = files.delete(id).await;
    });
    id
}

async fn create_item(
    app: &TestApp,
    item_type: &str,
    title: &str,
    fields: serde_json::Value,
) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
        )
        .await
        .expect("create item")
        .id
}

async fn get_page(app: &TestApp, item: Uuid, ip_key: &str) -> String {
    let response = app
        .request(
            Request::get(format!("/item/{item}"))
                .header("x-forwarded-for", common::test_ip_for(ip_key))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The item's own content: the `<article>` of the page.
fn article(html: &str) -> &str {
    let start = html.find("<article").expect("an <article>");
    let end = html[start..].find("</article>").expect("an </article>");
    &html[start..start + end]
}

/// The words of `html`: its text with every tag and attribute removed.
fn words(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// The `alt` of each `<img` in `html`.
fn alts(html: &str) -> Vec<String> {
    html.split("<img ")
        .skip(1)
        .map(|tag| {
            let tag = &tag[..tag.find('>').unwrap()];
            let start = tag
                .find(" alt=\"")
                .map(|i| i + 6)
                .or_else(|| tag.starts_with("alt=\"").then_some(5))
                .expect("an alt attribute");
            tag[start..start + tag[start..].find('"').unwrap()].to_string()
        })
        .collect()
}

fn assert_no_labels(html: &str) {
    let text = words(html);
    for label in [
        "Alt Text", "File:", "Caption:", "Credit:", "File", "Caption", "Credit",
    ] {
        assert!(!text.contains(label), "the page says {label:?}:\n{html}");
    }
}

/// A media item with the image, alt text, caption and credit; its page.
async fn full_media(app: &TestApp, ip_key: &str) -> (String, Uuid) {
    let tag = suffix();
    let media_type = format!("b498_full_{tag}");
    put_media_type(app, &media_type).await;
    let file = upload(app, &format!("full-{tag}.png"), "image/png", &small_png()).await;
    let id = create_item(
        app,
        &media_type,
        &format!("Harbor {tag}"),
        serde_json::json!({
            "field_file": file.to_string(),
            "field_alt_text": "Rain hat on a boat",
            "field_caption": { "value": "<p>On the water</p><script>alert(1)</script>", "format": "filtered_html" },
            "field_credit": "Ann Photographer",
        }),
    )
    .await;
    (get_page(app, id, ip_key).await, id)
}

#[test]
fn a_media_page_shows_the_alt_text_only_in_the_alt_attribute() {
    run_test(async {
        let app = shared_app().await;
        let (page, _) = full_media(app, "b498_alt").await;
        let article = article(&page);
        assert_eq!(alts(article), ["Rain hat on a boat"], "{article}");
        assert!(!words(article).contains("Rain hat on a boat"), "{article}");
    });
}

#[test]
fn a_media_page_has_no_field_labels() {
    run_test(async {
        let app = shared_app().await;
        let (page, _) = full_media(app, "b498_labels").await;
        assert_no_labels(article(&page));
    });
}

#[test]
fn a_media_page_puts_the_caption_and_credit_in_one_figcaption_under_the_image() {
    run_test(async {
        let app = shared_app().await;
        let (page, _) = full_media(app, "b498_caption").await;
        let article = article(&page);
        assert_eq!(article.matches("<figure").count(), 1, "{article}");
        assert_eq!(article.matches("<img ").count(), 1, "{article}");
        let start = article.find("<figcaption>").expect("a figcaption");
        let caption = &article[start
            ..start
                + article[start..]
                    .find("</figcaption>")
                    .expect("a closed figcaption")];
        assert!(caption.contains("<p>On the water</p>"), "{article}");
        assert!(
            caption.contains("<span class=\"media__credit\">Ann Photographer</span>"),
            "{article}"
        );
        assert!(article.find("<img ").unwrap() < article.find("<figcaption>").unwrap());
        assert!(
            !article.contains("<script>alert"),
            "the caption is filtered:\n{article}"
        );
    });
}

#[test]
fn an_empty_alt_text_falls_back_to_the_words_of_the_files_own_media_item_then_to_nothing() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b498_fall_{tag}");
        put_media_type(app, &media_type).await;
        let file = upload(app, &format!("fall-{tag}.png"), "image/png", &small_png()).await;
        let sql = "UPDATE item SET fields = fields || jsonb_build_object('alt', $2::text) \
                   WHERE id = (SELECT media_id FROM file_managed WHERE id = $1)";
        let page_with_file_alt = |alt: Option<&'static str>, key: &'static str| {
            let media_type = media_type.clone();
            async move {
                sqlx::query(sql)
                    .bind(file)
                    .bind(alt)
                    .execute(&app.db)
                    .await
                    .unwrap();
                let id = create_item(
                    app,
                    &media_type,
                    &format!("Fallback {key} {}", suffix()),
                    serde_json::json!({ "field_file": file.to_string(), "field_alt_text": "  " }),
                )
                .await;
                alts(article(&get_page(app, id, key).await))
            }
        };
        // The first item to use the file gives it its media item.
        assert_eq!(page_with_file_alt(None, "b498_fa2").await, [""]);
        assert_eq!(
            page_with_file_alt(Some("From the file"), "b498_fa1").await,
            ["From the file"]
        );
    });
}

#[test]
fn a_media_page_with_no_caption_and_no_credit_has_no_figcaption() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b498_bare_{tag}");
        put_media_type(app, &media_type).await;
        let file = upload(app, &format!("bare-{tag}.png"), "image/png", &small_png()).await;
        let id = create_item(
            app,
            &media_type,
            &format!("Bare {tag}"),
            serde_json::json!({ "field_file": file.to_string(), "field_alt_text": "Plain" }),
        )
        .await;
        let page = get_page(app, id, "b498_bare").await;
        let article = article(&page);
        assert_eq!(article.matches("<img ").count(), 1, "{article}");
        assert!(!article.contains("<figcaption"), "{article}");
    });
}

#[test]
fn a_media_page_for_a_document_links_it_with_filename_and_size_and_no_alt_text() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b498_doc_{tag}");
        put_media_type(app, &media_type).await;
        let filename = format!("report-{tag}.pdf");
        let file = upload(app, &filename, "application/pdf", &small_pdf()).await;
        let id = create_item(
            app,
            &media_type,
            &format!("Report {tag}"),
            serde_json::json!({ "field_file": file.to_string(), "field_alt_text": "Words that are alt text" }),
        )
        .await;
        let page = get_page(app, id, "b498_doc").await;
        let article = article(&page);
        assert!(article.contains(&format!(">{filename}</a>")), "{article}");
        assert!(article.contains("field__file-size"), "{article}");
        assert!(!article.contains("<img"), "{article}");
        assert!(!article.contains("Words that are alt text"), "{article}");
        assert_no_labels(article);
    });
}

/// A published page of a new type referencing `media`; its HTML.
async fn referencing_page(app: &TestApp, media_type: &str, media: Uuid, ip_key: &str) -> String {
    let page_type = format!("b498_ref_{}", suffix());
    put_type(
        app,
        &page_type,
        &[FieldDefinition::new(
            "field_media",
            FieldType::RecordReference(media_type.to_string()),
        )
        .label("Media")],
    )
    .await;
    let id = create_item(
        app,
        &page_type,
        "About the harbor",
        serde_json::json!({ "field_media": media.to_string() }),
    )
    .await;
    get_page(app, id, ip_key).await
}

#[test]
fn a_page_referencing_a_media_item_shows_its_caption_and_credit_under_the_image() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b498_rmed_{tag}");
        put_media_type(app, &media_type).await;
        let file = upload(app, &format!("ref-{tag}.png"), "image/png", &small_png()).await;
        let media = create_item(
            app,
            &media_type,
            &format!("Referenced {tag}"),
            serde_json::json!({
                "field_file": file.to_string(),
                "field_alt_text": "Alt",
                "field_caption": { "value": "<p>Under the image</p><script>alert(1)</script>", "format": "filtered_html" },
                "field_credit": "Ann Photographer",
            }),
        )
        .await;
        let page = referencing_page(app, &media_type, media, "b498_ref").await;
        let article = article(&page);
        let start = article.find("<figure>").expect("a figure");
        let figure =
            &article[start..start + article[start..].find("</figure>").expect("a closed figure")];
        assert!(figure.find("<img ").unwrap() < figure.find("<figcaption>").expect("a figcaption"));
        assert!(figure.contains("<p>Under the image</p>"), "{article}");
        assert!(
            figure.contains("<span class=\"media__credit\">Ann Photographer</span>"),
            "{article}"
        );
        assert!(!article.contains("<script>alert"), "{article}");
    });
}

#[test]
fn a_page_referencing_a_media_item_with_neither_prints_no_figcaption() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b498_rbare_{tag}");
        put_media_type(app, &media_type).await;
        let file = upload(app, &format!("rbare-{tag}.png"), "image/png", &small_png()).await;
        let media = create_item(
            app,
            &media_type,
            &format!("Bare ref {tag}"),
            serde_json::json!({ "field_file": file.to_string(), "field_alt_text": "Alt" }),
        )
        .await;
        let page = referencing_page(app, &media_type, media, "b498_rbare").await;
        let article = article(&page);
        assert_eq!(article.matches("<img ").count(), 1, "{article}");
        assert!(!article.contains("<figcaption"), "{article}");
    });
}
