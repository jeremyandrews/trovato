#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]
//! Where a browser lands after saving an item, and the alias on the add form
//! (B157b: K-item-save-json, B154, K-admin-save-landing, K-item-form-alias,
//! K-upload-csrf).
//!
//! - A form post to `/item/add/{type}` or `/item/{id}/edit` answered with the
//!   JSON `ItemResponse`: a browser showed raw JSON and no message. It now
//!   redirects to the item, at its alias, with "has been created" or "has
//!   been updated" shown there. A JSON body still gets JSON.
//! - The admin add and edit forms landed on `/admin/content`; they land on the
//!   item, as Drupal lands an editor on the post they saved.
//! - Only `/item/{id}/edit` had a URL alias input. Every item form has it now,
//!   and an alias given on an add form is the new item's address.
//! - An image uploaded from the item form (the page's token in
//!   `X-CSRF-Token`) leaves the form's own `_token` valid for the save.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for};
use uuid::Uuid;

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("x-forwarded-for", test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle)?;
    let start = html[..at].rfind('<')?;
    let end = at + html[at..].find('>')?;
    let tag = &html[start..end];
    let vat = tag.find(r#"value=""#)? + 7;
    let vend = tag[vat..].find('"')? + vat;
    Some(tag[vat..vend].to_string())
}

/// The page's own token, from `<meta name="csrf-token">`: what a script on
/// the page sends.
fn meta_token(html: &str) -> String {
    let marker = r#"<meta name="csrf-token" content=""#;
    let start = html.find(marker).expect("a csrf-token meta tag") + marker.len();
    let end = start + html[start..].find('"').unwrap();
    html[start..end].to_string()
}

/// The item form's `_token` and `_form_build_id`, as a body prefix.
fn form_tokens(html: &str) -> String {
    let at = html
        .find(r#"name="_form_build_id""#)
        .expect("a form build id");
    let scoped = &html[html[..at].rfind("<form").unwrap()..];
    format!(
        "_token={}&_form_build_id={}",
        urlencoding::encode(&input_value(scoped, "_token").unwrap()),
        urlencoding::encode(&input_value(scoped, "_form_build_id").unwrap()),
    )
}

async fn post_form(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    body: String,
) -> axum::response::Response {
    app.request_with_cookies(
        Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", test_ip_for(cookies))
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

/// Open `form_uri`, post it with `fields`, and return the response.
async fn submit(
    app: &TestApp,
    cookies: &str,
    form_uri: &str,
    fields: &str,
) -> axum::response::Response {
    let (status, html) = get(app, cookies, form_uri).await;
    assert_eq!(status, StatusCode::OK, "GET {form_uri}");
    post_form(
        app,
        cookies,
        form_uri,
        format!("{}&{fields}", form_tokens(&html)),
    )
    .await
}

fn location(response: &axum::response::Response) -> String {
    response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

async fn item_titled(app: &TestApp, title: &str) -> Uuid {
    let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE title = $1")
        .bind(title)
        .fetch_one(&app.db)
        .await
        .expect("the form saved the item");
    forget_item(app, id);
    id
}

fn forget_item(app: &TestApp, id: Uuid) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
}

async fn admin_session(app: &TestApp, prefix: &str) -> String {
    let name = common::username(prefix);
    app.create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await
}

fn unique(prefix: &str) -> String {
    format!("{prefix} {}", &Uuid::now_v7().simple().to_string()[20..])
}

/// B154: the item form's save is a redirect to the new item with the message,
/// not the JSON `ItemResponse`, and an edit lands on the item the same way.
#[test]
fn the_item_forms_land_on_the_item_with_a_message() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app, "b157b_land").await;
        let title = unique("B157b landing");

        let response = submit(
            app,
            &cookies,
            "/item/add/page",
            &format!("title={}&body=hello", urlencoding::encode(&title)),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "a redirect, not JSON"
        );
        let id = item_titled(app, &title).await;
        assert_eq!(location(&response), format!("/item/{id}"));
        let (status, page) = get(app, &cookies, &location(&response)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            page.contains(&format!("{title} has been created.")),
            "the item page shows the created message"
        );

        let edited = format!("{title} edited");
        let response = submit(
            app,
            &cookies,
            &format!("/item/{id}/edit"),
            &format!("title={}&body=again", urlencoding::encode(&edited)),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), format!("/item/{id}"));
        let (_, page) = get(app, &cookies, &location(&response)).await;
        assert!(page.contains(&format!("{edited} has been updated.")));
    });
}

/// The JSON API is unchanged: a JSON create still answers with the item.
#[test]
fn a_json_create_still_answers_json() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app, "b157b_json").await;
        let (_, html) = get(app, &cookies, "/item/add/page").await;
        let token = meta_token(&html);
        let title = unique("B157b json");
        let response = app
            .request_with_cookies(
                Request::post("/item/add/page")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("X-CSRF-Token", token)
                    .header("x-forwarded-for", test_ip_for(&cookies))
                    .body(Body::from(
                        serde_json::json!({ "title": title, "status": 1 }).to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = serde_json::from_str(&body_string(response).await).unwrap();
        let id = item_titled(app, &title).await;
        assert_eq!(body["id"], id.to_string());
    });
}

/// An alias given on the add form is the new item's address, and the save
/// lands there.
#[test]
fn an_alias_given_on_the_add_form_is_where_the_item_lives() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app, "b157b_alias").await;
        let (_, form) = get(app, &cookies, "/item/add/page").await;
        assert!(
            form.contains(r#"name="url_alias""#),
            "the add form has the URL alias input"
        );
        let title = unique("B157b alias");
        let alias = format!(
            "/b157b-alias-{}",
            &Uuid::now_v7().simple().to_string()[20..]
        );
        let response = submit(
            app,
            &cookies,
            "/item/add/page",
            &format!(
                "title={}&body=x&url_alias={}",
                urlencoding::encode(&title),
                urlencoding::encode(&alias)
            ),
        )
        .await;
        item_titled(app, &title).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), alias);
        let (status, page) = get(app, &cookies, &alias).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains(&title));
    });
}

/// The landing is the item's alias, so an alias must not name another site:
/// `//host/x` is stored as `/host/x`, and one already stored that way (from
/// before, or written to the table directly) is not followed off the site.
#[test]
fn a_save_never_lands_on_another_site() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app, "b157b_offsite").await;
        let title = unique("B157b offsite");
        let host = format!(
            "b157b-{}.example",
            &Uuid::now_v7().simple().to_string()[20..]
        );

        let response = submit(
            app,
            &cookies,
            "/item/add/page",
            &format!(
                "title={}&body=x&url_alias={}",
                urlencoding::encode(&title),
                urlencoding::encode(&format!("//{host}/x"))
            ),
        )
        .await;
        let id = item_titled(app, &title).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), format!("/{host}/x"));

        // An alias already stored with two slashes.
        sqlx::query("UPDATE url_alias SET alias = $1 WHERE source = $2")
            .bind(format!("//{host}/x"))
            .bind(format!("/item/{id}"))
            .execute(&app.db)
            .await
            .unwrap();
        let response = submit(
            app,
            &cookies,
            &format!("/item/{id}/edit"),
            &format!(
                "title={}&body=y&url_alias={}",
                urlencoding::encode(&title),
                urlencoding::encode(&format!("//{host}/x"))
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), format!("/item/{id}"));
    });
}

/// The admin add and edit forms land on the item, and the admin add form
/// carries the alias input too.
#[test]
fn the_admin_forms_land_on_the_item() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin_session(app, "b157b_admin").await;
        let title = unique("B157b admin");
        let alias = format!(
            "/b157b-admin-{}",
            &Uuid::now_v7().simple().to_string()[20..]
        );

        let response = submit(
            app,
            &cookies,
            "/admin/content/add/page",
            &format!(
                "title={}&body=x&url_alias={}",
                urlencoding::encode(&title),
                urlencoding::encode(&alias)
            ),
        )
        .await;
        let id = item_titled(app, &title).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            location(&response),
            alias,
            "the admin add lands on the item"
        );
        let (_, page) = get(app, &cookies, &alias).await;
        assert!(page.contains("has been created."));

        let response = submit(
            app,
            &cookies,
            &format!("/admin/content/{id}/edit"),
            &format!(
                "title={}&body=y&url_alias={}",
                urlencoding::encode(&title),
                urlencoding::encode(&alias)
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            location(&response),
            alias,
            "the admin edit lands on the item"
        );
    });
}

/// K-upload-csrf: an image uploaded from the item form with the page's token
/// leaves the form's `_token` good for the save, and the saved item holds the
/// file.
#[test]
fn an_item_with_an_uploaded_image_saves_through_the_form() {
    run_test(async {
        use trovato_sdk::types::{FieldDefinition, FieldType};

        let app = shared_app().await;
        let type_name = format!("b157b_img_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let image = FieldDefinition::new("field_image", FieldType::File).label("Image");
        app.state
            .content_types()
            .replace(
                &type_name,
                "B157b Image",
                None,
                serde_json::json!({ "fields": [image] }),
            )
            .await
            .expect("create the image type");
        app.cleanup_content_type_on_exit(&type_name);
        let pool = app.db.clone();
        let item_type = type_name.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                .bind(&item_type)
                .execute(&pool)
                .await;
        });

        let cookies = admin_session(app, "b157b_upload").await;
        let form_uri = format!("/item/add/{type_name}");
        let (status, html) = get(app, &cookies, &form_uri).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("file-upload-widget"), "the image widget");

        // The widget's upload: the page's token, never the form's.
        let png = {
            let img =
                image::RgbImage::from_fn(4, 4, |x, y| image::Rgb([x as u8 * 60, y as u8 * 60, 9]));
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        };
        let boundary = "----b157bUploadBoundary";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"b157b.png\"\r\n\
             Content-Type: image/png\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(&png);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let upload = app
            .request_with_cookies(
                Request::post("/file/upload")
                    .header(
                        header::CONTENT_TYPE,
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .header("X-CSRF-Token", meta_token(&html))
                    .header("x-forwarded-for", test_ip_for(&cookies))
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(upload.status(), StatusCode::OK, "the upload");
        let uploaded: serde_json::Value = serde_json::from_str(&body_string(upload).await).unwrap();
        let file_id = uploaded["file"]["id"].as_str().unwrap().to_string();
        let file_uuid = Uuid::parse_str(&file_id).unwrap();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM file_managed WHERE id = $1")
                .bind(file_uuid)
                .execute(&pool)
                .await;
        });

        // The save, with the form's own token from the same page.
        let title = unique("B157b image");
        let response = post_form(
            app,
            &cookies,
            &form_uri,
            format!(
                "{}&title={}&field_image={file_id}",
                form_tokens(&html),
                urlencoding::encode(&title)
            ),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "the form's token survived the upload"
        );
        let id = item_titled(app, &title).await;
        let fields: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(fields["field_image"], serde_json::json!(file_id));
    });
}
