#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]
//! A page that references a media item shows the media item's image (B459).
//!
//! `view_item` built each `referenced_items` entry from three keys (id, title
//! and type) and resolved File fields only for the item being viewed, so a
//! page with a `RecordReference` to a media item printed the media item's
//! uuid as text and never reached its file. These tests pin what an anonymous
//! visitor of a published page sees with the shipped theme:
//!
//! - a referenced image media item is an `<img>` whose `src` is the file's
//!   address, or its image style's when the field names one, and whose `alt`
//!   is the media item's alt text;
//! - a referenced media item holding another kind of file links it by name;
//! - a file the visitor may not be served is left out, and so is a media item
//!   the visitor may not view, file and all;
//! - the media item's own page shows its file.
//!
//! Every test removes the types, items and files it created.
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
        .replace(name, "Referenced media probe", None, settings)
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
/// the test ends. Returns the file id and its stored URI.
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

/// The media type `name`, shaped as `trovato_media` declares it: a File field
/// and its alt text.
async fn put_media_type(app: &TestApp, name: &str) {
    cleanup_type(app, name);
    put_type(
        app,
        name,
        &[
            FieldDefinition::new("field_file", FieldType::File).label("File"),
            FieldDefinition::new("field_alt_text", FieldType::Text { max_length: None })
                .label("Alt text"),
        ],
    )
    .await;
}

/// The page type `name` with one `RecordReference` to `media_type`, named
/// `field_media`, whose display settings name `image_style` when given.
async fn put_page_type(app: &TestApp, name: &str, media_type: &str, image_style: Option<&str>) {
    let mut media = FieldDefinition::new(
        "field_media",
        FieldType::RecordReference(media_type.to_string()),
    )
    .label("Media");
    if let Some(style) = image_style {
        media.settings = serde_json::json!({ "image_style": style });
    }
    cleanup_type(app, name);
    put_type(app, name, &[media]).await;
}

/// A published media item of `media_type` holding `file_id`, and a published
/// page of `page_type` referencing it. Returns (media id, page id).
async fn media_and_page(
    app: &TestApp,
    media_type: &str,
    page_type: &str,
    file_id: Uuid,
    alt: &str,
    tag: &str,
) -> (Uuid, Uuid) {
    let media_id = create_item(
        app,
        media_type,
        &format!("Harbor photo {tag}"),
        1,
        serde_json::json!({ "field_file": file_id.to_string(), "field_alt_text": alt }),
    )
    .await;
    let page_id = create_item(
        app,
        page_type,
        &format!("About the harbor {tag}"),
        1,
        serde_json::json!({ "field_media": media_id.to_string() }),
    )
    .await;
    (media_id, page_id)
}

/// Every `<img>` in `html` whose `src` is `src`.
fn images_of<'a>(html: &'a str, src: &str) -> Vec<&'a str> {
    tags(html, "img")
        .into_iter()
        .filter(|t| attribute(t, "src").as_deref() == Some(src))
        .collect()
}

/// The regression: a page referencing an image media item renders an `<img>`
/// of the file with the media item's alt text, lazily loaded, and no longer
/// prints the media item's uuid.
#[test]
fn a_page_referencing_a_media_item_shows_its_image() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b459_media_{tag}");
        let page_type = format!("b459_page_{tag}");
        put_media_type(app, &media_type).await;
        put_page_type(app, &page_type, &media_type, None).await;

        let (file_id, uri) =
            upload(app, &format!("harbor-{tag}.png"), "image/png", &small_png()).await;
        let alt = format!("Boats moored in the harbor at dawn {tag}");
        let (media_id, page_id) =
            media_and_page(app, &media_type, &page_type, file_id, &alt, &tag).await;

        let (status, html) =
            get_anonymous(app, &format!("/item/{page_id}"), "b459_ref_image").await;
        assert_eq!(status, StatusCode::OK, "{html}");

        let url = app.state.files().storage().public_url(&uri);
        let images = images_of(&html, &url);
        assert_eq!(
            images.len(),
            1,
            "one <img> of the media file at {url}:\n{html}"
        );
        assert_eq!(attribute(images[0], "alt").as_deref(), Some(alt.as_str()));
        assert_eq!(attribute(images[0], "loading").as_deref(), Some("lazy"));
        assert_no_id(&html, media_id, "media item");
        assert_no_id(&html, file_id, "file");
    });
}

/// The field's display settings name an image style: the `<img>` shows the
/// style's derivative of the file, which the style route serves.
#[test]
fn the_image_style_the_field_names_is_the_image_source() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b459_smedia_{tag}");
        let page_type = format!("b459_spage_{tag}");
        put_media_type(app, &media_type).await;
        put_page_type(app, &page_type, &media_type, Some("thumbnail")).await;

        let (file_id, uri) =
            upload(app, &format!("styled-{tag}.png"), "image/png", &small_png()).await;
        let alt = format!("A styled harbor {tag}");
        let (_, page_id) = media_and_page(app, &media_type, &page_type, file_id, &alt, &tag).await;

        let (status, html) =
            get_anonymous(app, &format!("/item/{page_id}"), "b459_ref_style").await;
        assert_eq!(status, StatusCode::OK, "{html}");

        let path = uri.strip_prefix("local://").unwrap();
        // The address the kernel builds for the style: versioned when the
        // style is loaded, as it is wherever the image styles plugin runs
        // (B478h).
        let styled = trovato_kernel::services::image_style::derivative_url("thumbnail", path)
            .expect("a style address");
        let images = images_of(&html, &styled);
        assert_eq!(
            images.len(),
            1,
            "one <img> of the thumbnail at {styled}:\n{html}"
        );
        assert_eq!(attribute(images[0], "alt").as_deref(), Some(alt.as_str()));
    });
}

/// A referenced media item holding a PDF links the file by its filename.
#[test]
fn a_referenced_media_item_with_another_file_links_it_by_name() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b459_pmedia_{tag}");
        let page_type = format!("b459_ppage_{tag}");
        put_media_type(app, &media_type).await;
        put_page_type(app, &page_type, &media_type, Some("thumbnail")).await;

        let name = format!("tide-table-{tag}.pdf");
        let (file_id, uri) = upload(app, &name, "application/pdf", &small_pdf()).await;
        let (_, page_id) =
            media_and_page(app, &media_type, &page_type, file_id, "unused", &tag).await;

        let (status, html) = get_anonymous(app, &format!("/item/{page_id}"), "b459_ref_pdf").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let url = app.state.files().storage().public_url(&uri);
        assert_eq!(links_to(&html, &url), vec![name], "{html}");
    });
}

/// A file the visitor may not be served is absent from the page even though
/// the media item referring to it is published: no `<img>`, no link, no name.
///
/// The file belongs only to a draft, so `/files/{path}` refuses it to an
/// anonymous visitor. The published media item holds its id in `field_file`
/// while that field was plain text, then the type makes it a File field, so
/// no write ever attached the file to the published media item.
#[test]
fn a_file_the_visitor_may_not_be_served_is_left_out() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b459_xmedia_{tag}");
        let page_type = format!("b459_xpage_{tag}");
        cleanup_type(app, &media_type);
        let file_as_text = FieldDefinition::new("field_file", FieldType::Text { max_length: None });
        let alt_text = FieldDefinition::new("field_alt_text", FieldType::Text { max_length: None });
        put_type(app, &media_type, &[file_as_text, alt_text.clone()]).await;
        put_page_type(app, &page_type, &media_type, None).await;

        let name = format!("secret-{tag}.png");
        let (file_id, uri) = upload(app, &name, "image/png", &small_png()).await;
        // The file's only referencing item is a draft.
        let draft_type = format!("b459_xdraft_{tag}");
        cleanup_type(app, &draft_type);
        put_type(
            app,
            &draft_type,
            &[FieldDefinition::new("field_file", FieldType::File)],
        )
        .await;
        create_item(
            app,
            &draft_type,
            &format!("Draft holding the secret {tag}"),
            0,
            serde_json::json!({ "field_file": file_id.to_string() }),
        )
        .await;

        let secret_alt = format!("Secret alt {tag}");
        let (media_id, page_id) =
            media_and_page(app, &media_type, &page_type, file_id, &secret_alt, &tag).await;
        // Now `field_file` is a File field.
        put_type(
            app,
            &media_type,
            &[
                FieldDefinition::new("field_file", FieldType::File),
                alt_text,
            ],
        )
        .await;

        // The anonymous visitor may not fetch the file itself.
        let url = app.state.files().storage().public_url(&uri);
        let (status, _) = get_anonymous(app, &url, "b459_ref_secret_file").await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "the file is not servable to anonymous"
        );

        let (status, html) =
            get_anonymous(app, &format!("/item/{page_id}"), "b459_ref_secret").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let path = uri.strip_prefix("local://").unwrap();
        assert!(
            !html.contains(path),
            "the page must not show the file's path:\n{html}"
        );
        assert!(
            !html.contains(&name),
            "the page must not show the file's name:\n{html}"
        );
        assert!(!html.contains(&secret_alt), "no image of the file:\n{html}");
        assert_no_id(&html, file_id, "file");
        // The media item itself is published, so it is still linked by title.
        assert!(
            html.contains(&format!("/item/{media_id}").replace('/', "&#x2F;"))
                || html.contains(&format!("/item/{media_id}")),
            "the viewable media item is still linked:\n{html}"
        );
    });
}

/// An unpublished media item referenced from a published page shows nothing
/// to an anonymous visitor: not its file, its alt text or its title.
#[test]
fn an_unpublished_media_item_does_not_leak_its_file() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b459_umedia_{tag}");
        let page_type = format!("b459_upage_{tag}");
        put_media_type(app, &media_type).await;
        put_page_type(app, &page_type, &media_type, None).await;

        let name = format!("unpublished-{tag}.png");
        let (file_id, uri) = upload(app, &name, "image/png", &small_png()).await;
        let alt = format!("Unpublished alt {tag}");
        let title = format!("Unpublished media {tag}");
        let media_id = create_item(
            app,
            &media_type,
            &title,
            0,
            serde_json::json!({ "field_file": file_id.to_string(), "field_alt_text": alt }),
        )
        .await;
        let page_id = create_item(
            app,
            &page_type,
            &format!("Published page {tag}"),
            1,
            serde_json::json!({ "field_media": media_id.to_string() }),
        )
        .await;

        let (status, html) =
            get_anonymous(app, &format!("/item/{page_id}"), "b459_ref_unpublished").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let path = uri.strip_prefix("local://").unwrap();
        assert!(
            !html.contains(path),
            "the page must not show the file's path:\n{html}"
        );
        assert!(
            !html.contains(&name),
            "the page must not show the file's name:\n{html}"
        );
        assert!(
            !html.contains(&alt),
            "the page must not show the alt text:\n{html}"
        );
        assert!(
            !html.contains(&title),
            "the page must not show the title:\n{html}"
        );
        assert_no_id(&html, file_id, "file");
        assert_no_id(&html, media_id, "media item");
    });
}

/// The media item's own page shows its file as an image.
#[test]
fn the_media_items_own_page_shows_its_file() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b459_omedia_{tag}");
        put_media_type(app, &media_type).await;
        let (file_id, uri) =
            upload(app, &format!("own-{tag}.png"), "image/png", &small_png()).await;
        let media_id = create_item(
            app,
            &media_type,
            &format!("Own page {tag}"),
            1,
            serde_json::json!({ "field_file": file_id.to_string(), "field_alt_text": "x" }),
        )
        .await;
        let (status, html) =
            get_anonymous(app, &format!("/item/{media_id}"), "b459_media_own").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let url = app.state.files().storage().public_url(&uri);
        assert_eq!(
            images_of(&html, &url).len(),
            1,
            "one <img> of the file:\n{html}"
        );
        assert_no_id(&html, file_id, "file");
    });
}

/// A referenced media item holding both an image and a PDF shows both: the
/// image, and the PDF as a link named by its filename.
#[test]
fn a_referenced_item_with_an_image_and_a_document_shows_both() {
    run_test(async {
        let app = shared_app().await;
        let tag = suffix();
        let media_type = format!("b459_bmedia_{tag}");
        let page_type = format!("b459_bpage_{tag}");
        cleanup_type(app, &media_type);
        put_type(
            app,
            &media_type,
            &[
                FieldDefinition::new("field_file", FieldType::File),
                FieldDefinition::new("field_document", FieldType::File),
                FieldDefinition::new("field_alt_text", FieldType::Text { max_length: None }),
            ],
        )
        .await;
        put_page_type(app, &page_type, &media_type, None).await;

        let (png_id, png_uri) =
            upload(app, &format!("both-{tag}.png"), "image/png", &small_png()).await;
        let pdf_name = format!("both-{tag}.pdf");
        let (pdf_id, pdf_uri) = upload(app, &pdf_name, "application/pdf", &small_pdf()).await;
        let alt = format!("Both alt {tag}");
        let media_id = create_item(
            app,
            &media_type,
            &format!("Both media {tag}"),
            1,
            serde_json::json!({
                "field_file": png_id.to_string(),
                "field_document": pdf_id.to_string(),
                "field_alt_text": alt,
            }),
        )
        .await;
        let page_id = create_item(
            app,
            &page_type,
            &format!("Both page {tag}"),
            1,
            serde_json::json!({ "field_media": media_id.to_string() }),
        )
        .await;

        let (status, html) = get_anonymous(app, &format!("/item/{page_id}"), "b459_ref_both").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let storage = app.state.files().storage();
        let images = images_of(&html, &storage.public_url(&png_uri));
        assert_eq!(images.len(), 1, "the image is shown:\n{html}");
        assert_eq!(attribute(images[0], "alt").as_deref(), Some(alt.as_str()));
        assert_eq!(
            links_to(&html, &storage.public_url(&pdf_uri)),
            vec![pdf_name],
            "the PDF is linked beside the image:\n{html}"
        );
    });
}

/// Deciding access for the items a page points at costs the same statements
/// for two items off Live as for ten: the stages are read once for the
/// batch, not once per item, and the group facts in at most one query. One
/// item off Live reads only its own stage.
///
/// The items are never stored: each sits on a stage id no stage has, which
/// makes the decision read the stage and deny, the case that read once per
/// item.
#[test]
fn deciding_access_for_off_live_references_costs_the_same_for_two_and_ten() {
    use std::sync::Arc;
    use tracing_subscriber::layer::SubscriberExt;
    use trovato_kernel::telemetry::RequestProfile;
    use trovato_kernel::telemetry::profile;
    use trovato_kernel::telemetry::query_listener::query_listener;
    // The binary's one global subscriber: a scoped one can miss the first
    // statement of a callsite whose interest was cached before it existed.
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(query_listener()),
        )
        .expect("the only subscriber in this binary");
    });
    run_test(async {
        let app = shared_app().await;
        let off_live = |n: usize| -> Vec<trovato_kernel::models::Item> {
            (0..n)
                .map(|i| trovato_kernel::models::Item {
                    id: Uuid::now_v7(),
                    current_revision_id: None,
                    item_type: "b459_off_live".to_string(),
                    title: format!("Off Live {i}"),
                    author_id: Uuid::now_v7(),
                    status: 1,
                    created: 0,
                    changed: 0,
                    promote: 0,
                    sticky: 0,
                    fields: serde_json::json!({}),
                    stage_id: Uuid::now_v7(),
                    language: "en".to_string(),
                    item_group_id: Uuid::now_v7(),
                    retention_days: None,
                    comment_mode: None,
                    kind: 0,
                })
                .collect()
        };
        let viewer = UserContext::anonymous();
        let count = |items: Vec<trovato_kernel::models::Item>| {
            let viewer = viewer.clone();
            async move {
                let profile = Arc::new(RequestProfile::new(None, false));
                let visible = profile::scope(
                    profile.clone(),
                    app.state.items().filter_viewable(items, &viewer, "view"),
                )
                .await;
                assert!(visible.is_empty(), "an item on a missing stage is denied");
                profile.snapshot().queries
            }
        };
        // Warm whatever the first decision loads once (the group types).
        count(off_live(3)).await;
        let one = count(off_live(1)).await;
        let two = count(off_live(2)).await;
        let ten = count(off_live(10)).await;
        assert_eq!(
            two, ten,
            "two and ten items off Live cost the same statements"
        );
        assert!(one <= two, "one item off Live costs {one}, two cost {two}");
    });
}
