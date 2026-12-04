#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The item page renders a File field as the file, never as its stored id.
//!
//! A File field stores a `file_managed` uuid. `render_item_fields` had arms for
//! Link, List and Telephone fields and none for File, so a File value fell to
//! the generic text rendering and the page read `Image: 0193…`. These tests pin
//! what an anonymous visitor of a published item sees with the shipped theme:
//!
//! - an image file is an `<img>` whose `src` is the file's public address and
//!   which carries an `alt`;
//! - any other file is a link to its public address whose text is its
//!   filename, one per value of a multi value field;
//! - a file the visitor may not be served (the rule `/files/{path}` applies)
//!   is left out, and so is its id;
//! - no file id appears in the page.
//!
//! Every test removes the type, items and files it created.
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

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A small but real PNG: 8x8 pixels.
fn small_png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([x as u8 * 30, y as u8 * 30, 90]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A minimal PDF the upload's magic byte check accepts.
fn small_pdf() -> Vec<u8> {
    b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n".to_vec()
}

/// A short unique suffix for names this test creates.
fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// Create (or replace) the content type `name` with `fields`, removed with its
/// items when the test ends.
async fn put_type(app: &TestApp, name: &str, fields: &[FieldDefinition]) {
    let settings = serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() });
    app.state
        .content_types()
        .replace(name, "File render probe", None, settings)
        .await
        .expect("create the content type");
}

/// Remove the type `name` and every item of it when the test ends. The items
/// go first: the type cannot be deleted while items of it exist.
fn cleanup_type(app: &TestApp, name: &str) {
    app.cleanup_content_type_on_exit(name);
    // Registered second so it runs first.
    let pool = app.db.clone();
    let item_type = name.to_string();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&item_type)
            .execute(&pool)
            .await;
    });
}

/// Upload a file owned by `Uuid::nil()`, removed (row and stored bytes) when
/// the test ends. Returns the file id, its stored URI and its filename.
async fn upload(app: &TestApp, filename: &str, mime: &str, data: &[u8]) -> (Uuid, String) {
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
    (up.id, up.uri)
}

/// Create an item of `item_type` as an administrator.
async fn create_item(
    app: &TestApp,
    item_type: &str,
    title: &str,
    status: i16,
    fields: serde_json::Value,
) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id
}

/// GET `path` as an anonymous visitor; the status and the body.
async fn get_anonymous(app: &TestApp, path: &str, ip_key: &str) -> (StatusCode, String) {
    let response = app
        .request(
            Request::get(path)
                .header("x-forwarded-for", common::test_ip_for(ip_key))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Undo the HTML escaping an attribute value or element text may carry.
fn unescape(s: &str) -> String {
    s.replace("&#x2F;", "/")
        .replace("&#47;", "/")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Every opening tag `<{name} ...>` in `html`, as written.
fn tags<'a>(html: &'a str, name: &str) -> Vec<&'a str> {
    let open = format!("<{name} ");
    let mut found = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find(&open) {
        let tail = &rest[start..];
        let end = tail.find('>').map_or(tail.len(), |e| e + 1);
        found.push(&tail[..end]);
        rest = &tail[end..];
    }
    found
}

/// The unescaped value of attribute `attr` in the opening tag `tag`.
fn attribute(tag: &str, attr: &str) -> Option<String> {
    let key = format!(" {attr}=\"");
    let start = tag.find(&key)? + key.len();
    let len = tag[start..].find('"')?;
    Some(unescape(&tag[start..start + len]))
}

/// Every `<a>` in `html` whose `href` is `href`, with its text.
fn links_to(html: &str, href: &str) -> Vec<String> {
    let mut texts = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("<a ") {
        let tail = &rest[start..];
        let Some(open_end) = tail.find('>') else {
            break;
        };
        let tag = &tail[..=open_end];
        let after = &tail[open_end + 1..];
        let close = after.find("</a>").unwrap_or(after.len());
        if attribute(tag, "href").as_deref() == Some(href) {
            texts.push(unescape(after[..close].trim()));
        }
        rest = &after[close..];
    }
    texts
}

/// Assert the page carries `id` in neither its hyphenated nor its simple form.
fn assert_no_id(html: &str, id: Uuid, what: &str) {
    assert!(
        !html.contains(&id.to_string()) && !html.contains(&id.simple().to_string()),
        "the page shows the {what}'s file id {id}:\n{html}"
    );
}

/// An image File field renders as an `<img>` of the file with an `alt`, a
/// multi value File field of PDFs as one link per file named by its filename,
/// and neither shows a file id.
#[test]
fn file_fields_render_as_an_image_and_as_links() {
    run_test(async {
        let app = shared_app().await;
        let type_name = format!("b157c_files_{}", suffix());
        let image = FieldDefinition::new("field_cover_image", FieldType::File).label("Cover image");
        let mut documents =
            FieldDefinition::new("field_documents", FieldType::File).label("Documents");
        documents.cardinality = -1;
        cleanup_type(app, &type_name);
        put_type(app, &type_name, &[image, documents]).await;

        let tag = suffix();
        let png_name = format!("cover-{tag}.png");
        let pdf_name = format!("programme-{tag}.pdf");
        let pdf2_name = format!("floor-plan-{tag}.pdf");
        let (png_id, png_uri) = upload(app, &png_name, "image/png", &small_png()).await;
        let (pdf_id, pdf_uri) = upload(app, &pdf_name, "application/pdf", &small_pdf()).await;
        let (pdf2_id, pdf2_uri) = upload(app, &pdf2_name, "application/pdf", &small_pdf()).await;

        let item_id = create_item(
            app,
            &type_name,
            &format!("File render {tag}"),
            1,
            serde_json::json!({
                "field_cover_image": png_id.to_string(),
                "field_documents": [pdf_id.to_string(), pdf2_id.to_string()],
            }),
        )
        .await;

        let (status, html) =
            get_anonymous(app, &format!("/item/{item_id}"), "b157c_file_render").await;
        assert_eq!(status, StatusCode::OK, "{html}");

        let storage = app.state.files().storage();
        let png_url = storage.public_url(&png_uri);
        let pdf_url = storage.public_url(&pdf_uri);
        let pdf2_url = storage.public_url(&pdf2_uri);

        let images: Vec<&str> = tags(&html, "img")
            .into_iter()
            .filter(|t| attribute(t, "src").as_deref() == Some(png_url.as_str()))
            .collect();
        assert_eq!(
            images.len(),
            1,
            "one <img> of the PNG at {png_url}:\n{html}"
        );
        let alt = attribute(images[0], "alt");
        assert!(
            alt.as_deref().is_some_and(|a| !a.trim().is_empty()),
            "the image carries a non-empty alt: {}",
            images[0]
        );

        assert_eq!(
            links_to(&html, &pdf_url),
            vec![pdf_name.clone()],
            "one link to the first PDF, named by its filename:\n{html}"
        );
        assert_eq!(
            links_to(&html, &pdf2_url),
            vec![pdf2_name.clone()],
            "one link to the second PDF, named by its filename:\n{html}"
        );

        assert_no_id(&html, png_id, "image");
        assert_no_id(&html, pdf_id, "first PDF");
        assert_no_id(&html, pdf2_id, "second PDF");
    });
}

/// A file the anonymous visitor may not be served is left out of the page,
/// id and all, while a servable file beside it still renders.
///
/// The private file is a PDF attached only to an unpublished item, so
/// `/files/{path}` refuses it to an anonymous visitor. The published item
/// holds its id in a field that was plain text when the item was saved and is
/// a File field now (the type was changed after the content was written), so
/// no write ever attached the file to the published item.
#[test]
fn a_file_the_visitor_may_not_be_served_is_left_out() {
    run_test(async {
        let app = shared_app().await;
        let type_name = format!("b157c_private_{}", suffix());
        let mut attachments =
            FieldDefinition::new("field_attachments", FieldType::File).label("Attachments");
        attachments.cardinality = -1;
        let notes_as_text = FieldDefinition::new(
            "field_notes",
            FieldType::Text {
                max_length: Some(255),
            },
        )
        .label("Notes");
        cleanup_type(app, &type_name);
        put_type(app, &type_name, &[attachments.clone(), notes_as_text]).await;

        let tag = suffix();
        let public_name = format!("public-{tag}.pdf");
        let secret_name = format!("secret-{tag}.pdf");
        let (public_id, public_uri) =
            upload(app, &public_name, "application/pdf", &small_pdf()).await;
        let (secret_id, secret_uri) =
            upload(app, &secret_name, "application/pdf", &small_pdf()).await;

        // The private file belongs to a draft.
        create_item(
            app,
            &type_name,
            &format!("Draft holding the secret {tag}"),
            0,
            serde_json::json!({ "field_attachments": [secret_id.to_string()] }),
        )
        .await;
        let item_id = create_item(
            app,
            &type_name,
            &format!("Published {tag}"),
            1,
            serde_json::json!({
                "field_attachments": [public_id.to_string()],
                "field_notes": secret_id.to_string(),
            }),
        )
        .await;

        // The type changes: the notes field holds files from now on.
        let mut notes_as_file = FieldDefinition::new("field_notes", FieldType::File).label("Notes");
        notes_as_file.cardinality = -1;
        put_type(app, &type_name, &[attachments, notes_as_file]).await;

        let storage = app.state.files().storage();
        let public_url = storage.public_url(&public_uri);
        let secret_url = storage.public_url(&secret_uri);
        let secret_path = format!("/files/{}", secret_uri.strip_prefix("local://").unwrap());
        let public_path = format!("/files/{}", public_uri.strip_prefix("local://").unwrap());

        // The rule the page must follow: the anonymous visitor is served the
        // public file and refused the private one.
        let (status, _) = get_anonymous(app, &public_path, "b157c_file_private").await;
        assert_eq!(status, StatusCode::OK, "the public file is served");
        let (status, _) = get_anonymous(app, &secret_path, "b157c_file_private").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "the private file is refused");

        let (status, html) =
            get_anonymous(app, &format!("/item/{item_id}"), "b157c_file_private").await;
        assert_eq!(status, StatusCode::OK, "{html}");

        assert_eq!(
            links_to(&html, &public_url),
            vec![public_name.clone()],
            "the servable file still renders as a link:\n{html}"
        );
        assert!(
            links_to(&html, &secret_url).is_empty() && !html.contains(&secret_name),
            "the private file does not appear:\n{html}"
        );
        assert_no_id(&html, secret_id, "private file");
        assert_no_id(&html, public_id, "public file");
    });
}

// -------------------------------------------------------------------------
// Query count: one lookup for the page's files, never one per file
// -------------------------------------------------------------------------

struct Events(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        self.0
            .lock()
            .unwrap()
            .push(event.metadata().target().to_string());
    }
}

/// The `sqlx::query` statements an anonymous GET of `path` issues, after one
/// GET to warm the caches the page reads.
async fn page_statements(app: &TestApp, path: &str) -> usize {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;
    let (status, _) = get_anonymous(app, path, "b157c_file_count").await;
    assert_eq!(status, StatusCode::OK);
    common::scoped_subscribers_see_every_callsite();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Events(seen.clone()));
    let (status, _) = get_anonymous(app, path, "b157c_file_count")
        .with_subscriber(subscriber)
        .await;
    assert_eq!(status, StatusCode::OK);
    let count = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|t| *t == "sqlx::query")
        .count();
    assert!(
        count > 0,
        "setup: the scoped subscriber saw no sqlx::query statement, so it is not capturing"
    );
    count
}

/// An item page with four files costs what one with a single file does, and
/// one whose File fields are empty costs no more than either: the files are
/// resolved in one lookup for the page, and not at all when there are none.
#[test]
fn an_item_pages_files_are_one_lookup_however_many() {
    run_test(async {
        let app = shared_app().await;
        let type_name = format!("b157c_count_{}", suffix());
        let image = FieldDefinition::new("field_cover_image", FieldType::File).label("Cover image");
        let mut documents =
            FieldDefinition::new("field_documents", FieldType::File).label("Documents");
        documents.cardinality = -1;
        cleanup_type(app, &type_name);
        put_type(app, &type_name, &[image, documents]).await;

        let tag = suffix();
        let (png_id, _) = upload(app, &format!("one-{tag}.png"), "image/png", &small_png()).await;
        let mut pdf_ids = Vec::new();
        for n in 0..3 {
            let (id, _) = upload(
                app,
                &format!("doc-{n}-{tag}.pdf"),
                "application/pdf",
                &small_pdf(),
            )
            .await;
            pdf_ids.push(id.to_string());
        }
        let (png2_id, _) = upload(app, &format!("two-{tag}.png"), "image/png", &small_png()).await;

        let one = create_item(
            app,
            &type_name,
            &format!("One file {tag}"),
            1,
            serde_json::json!({ "field_cover_image": png_id.to_string() }),
        )
        .await;
        let four = create_item(
            app,
            &type_name,
            &format!("Four files {tag}"),
            1,
            serde_json::json!({
                "field_cover_image": png2_id.to_string(),
                "field_documents": pdf_ids,
            }),
        )
        .await;
        let none = create_item(
            app,
            &type_name,
            &format!("No files {tag}"),
            1,
            serde_json::json!({}),
        )
        .await;

        let one_count = page_statements(app, &format!("/item/{one}")).await;
        let four_count = page_statements(app, &format!("/item/{four}")).await;
        let none_count = page_statements(app, &format!("/item/{none}")).await;
        assert_eq!(
            one_count, four_count,
            "an item page's queries must not grow with its files: {one_count} for one \
             file, {four_count} for four"
        );
        assert!(
            none_count < one_count,
            "a page with no file values resolves no files: {none_count} statements, \
             {one_count} with one file"
        );
    });
}
