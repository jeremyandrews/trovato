#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]
//! An image an author uploads on the front end item form is kept and shown.
//!
//! Each test is one person's whole way through: an author who is no
//! administrator opens the form, uploads a PNG through `/file/upload` with the
//! page's token as `static/js/file-upload.js` does, and posts the form with the
//! uploaded file's id in the widget's hidden input. Then an anonymous visitor
//! opens the published page, finds the image on it, and fetches it.
//!
//! What the script itself puts in the input is held by
//! `static/js/test/file-upload-visibility.test.js`.
//!
//! Requires Postgres and Redis (the shared `TestApp`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

async fn bytes_of(response: Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read the body")
        .to_vec()
}

/// GET `uri` as the session `cookies`, `""` for an anonymous visitor.
async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let request = Request::get(uri)
        .header("x-forwarded-for", test_ip_for(cookies))
        .body(Body::empty())
        .unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    (
        status,
        String::from_utf8_lossy(&bytes_of(response).await).to_string(),
    )
}

/// A PNG no other upload of these tests equals.
fn png(shade: u8) -> Vec<u8> {
    let image = image::RgbImage::from_fn(8, 8, |x, y| {
        image::Rgb([x as u8 * 30, y as u8 * 30, shade])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// The `src` of an `<img ` tag, given from after its name on.
fn image_address(tag: &str) -> Option<String> {
    let start = tag.find(r#"src=""#)? + 5;
    let end = start + tag[start..].find('"')?;
    Some(tag[start..end].replace("&#x2F;", "/").replace("&amp;", "&"))
}

/// A content type of the test's own, and an author who may create, publish and
/// edit their own items of it and holds nothing else.
struct Author {
    app: &'static TestApp,
    item_type: String,
    cookies: String,
}

impl Author {
    async fn of_type(fields: &[FieldDefinition]) -> Self {
        let app = shared_app().await;
        let item_type = format!("b590_{}", &Uuid::now_v7().simple().to_string()[16..]);
        app.state
            .content_types()
            .replace(&item_type, "Story", None, json!({ "fields": fields }))
            .await
            .expect("create the type");
        app.cleanup_content_type_on_exit(&item_type);

        let create = format!("create {item_type} content");
        let edit = format!("edit own {item_type}");
        let name = common::username("b590author");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        common::remove_account_on_exit(app, &name);
        let id = common::user_id_of(app, &name).await;
        common::grant_via_role(
            app,
            id,
            &["access content", "publish content", &create, &edit],
        )
        .await;
        let cookies = app.login(&name, "test-password-123").await;

        // The items go first, then the files with the media items made for
        // them, and the account last: cleanups run newest first.
        let type_name = item_type.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                .bind(&type_name)
                .execute(&app.db)
                .await;
            let files: Vec<(Uuid, Option<Uuid>)> =
                sqlx::query_as("SELECT id, media_id FROM file_managed WHERE owner_id = $1")
                    .bind(id)
                    .fetch_all(&app.db)
                    .await
                    .unwrap_or_default();
            for (file, media) in files {
                let _ = app.state.files().delete(file).await;
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(media)
                    .execute(&app.db)
                    .await;
            }
        });
        Self {
            app,
            item_type,
            cookies,
        }
    }

    /// Open the form at `uri`, as the page a browser holds while it uploads.
    async fn open(&self, uri: &str) -> String {
        let (status, html) = get(self.app, &self.cookies, uri).await;
        assert_eq!(status, StatusCode::OK, "GET {uri}");
        html
    }

    /// Upload `data` from the open form `html`, as the widget's script does:
    /// the page's token, and the id of the answer.
    async fn upload(&self, html: &str, data: &[u8]) -> String {
        let marker = r#"<meta name="csrf-token" content=""#;
        let start = html.find(marker).expect("the page's token") + marker.len();
        let token = &html[start..start + html[start..].find('"').unwrap()];
        let boundary = "----b590Boundary";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"photo.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let request = Request::post("/file/upload")
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header("X-CSRF-Token", token)
            .header("x-forwarded-for", test_ip_for(&self.cookies))
            .body(Body::from(body))
            .unwrap();
        let response = self.app.request_with_cookies(request, &self.cookies).await;
        let status = response.status();
        let answer: Value = serde_json::from_slice(&bytes_of(response).await).unwrap();
        assert_eq!(status, StatusCode::OK, "the upload: {answer}");
        answer["file"]["id"]
            .as_str()
            .expect("the file's id")
            .to_string()
    }

    /// Post the open form `html` to `uri` with `fields` and Published ticked,
    /// and return the id of the saved item titled `title`.
    async fn publish(
        &self,
        uri: &str,
        html: &str,
        title: &str,
        fields: &[(&str, &str)],
    ) -> Uuid {
        // The item form is the page's form that posts to `uri`.
        let at = html.find(r#"name="_form_build_id""#).expect("the form");
        let form = &html[html[..at].rfind("<form").unwrap()..];
        for (name, _) in fields {
            assert!(
                form.contains(&format!(r#"name="{name}""#)),
                "the form has an input {name}"
            );
        }
        let hidden = |name: &str| common::input_value_in(form, name).expect("a hidden input");
        let (token, build) = (hidden("_token"), hidden("_form_build_id"));
        let rendered = hidden("_status_rendered");
        let mut pairs = vec![
            ("_token", token.as_str()),
            ("_form_build_id", build.as_str()),
            ("_status_rendered", rendered.as_str()),
            ("status", "1"),
            ("title", title),
        ];
        pairs.extend_from_slice(fields);
        let body = pairs
            .iter()
            .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let request = Request::post(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", test_ip_for(&self.cookies))
            .body(Body::from(body))
            .unwrap();
        let response = self.app.request_with_cookies(request, &self.cookies).await;
        let status = response.status();
        let answer = bytes_of(response).await;
        assert_eq!(
            status,
            StatusCode::SEE_OTHER,
            "POST {uri}: {}",
            String::from_utf8_lossy(&answer)
        );
        let (id, published): (Uuid, i16) =
            sqlx::query_as("SELECT id, status FROM item WHERE type = $1 AND title = $2")
                .bind(&self.item_type)
                .bind(title)
                .fetch_one(&self.app.db)
                .await
                .expect("the form saved the item");
        assert_eq!(published, 1, "the item is published");
        id
    }

    async fn stored(&self, item: Uuid) -> Value {
        sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&self.app.db)
            .await
            .expect("the stored fields")
    }

    /// Assert an anonymous visitor to `item` finds `file` on the page as an
    /// image, and that its address answers with `data`.
    async fn assert_seen(&self, item: Uuid, file: &str, data: &[u8]) {
        let (status, page) = get(self.app, "", &format!("/item/{item}")).await;
        assert_eq!(status, StatusCode::OK, "the published page");
        let uri: String = sqlx::query_scalar("SELECT uri FROM file_managed WHERE id = $1")
            .bind(Uuid::parse_str(file).unwrap())
            .fetch_one(&self.app.db)
            .await
            .expect("the file is kept");
        let name = uri.rsplit('/').next().unwrap();
        let address = page
            .split("<img ")
            .skip(1)
            .filter_map(image_address)
            .find(|src| src.ends_with(name))
            .unwrap_or_else(|| panic!("no image of {uri} on the page:\n{page}"));
        let path = &address[address.find("/files/").expect("a file address")..];
        let request = Request::get(path).body(Body::empty()).unwrap();
        let response = self.app.request(request).await;
        assert_eq!(response.status(), StatusCode::OK, "anonymous GET {path}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
        assert!(bytes_of(response).await == data, "{path} is the upload");
    }
}

fn image_field() -> FieldDefinition {
    FieldDefinition::new("field_image", FieldType::File).label("Image")
}

#[test]
fn an_image_uploaded_on_the_add_form_is_on_the_published_page() {
    run_test(async {
        let author = Author::of_type(&[image_field()]).await;
        let uri = format!("/item/add/{}", author.item_type);
        let html = author.open(&uri).await;
        let data = png(1);
        let file = author.upload(&html, &data).await;
        let item = author
            .publish(&uri, &html, "One image", &[("field_image", &file)])
            .await;

        assert_eq!(author.stored(item).await["field_image"], json!(file));
        author.assert_seen(item, &file, &data).await;
    });
}

/// The image is one field of several, beside a field of many images.
#[test]
fn an_image_among_several_fields_is_kept_with_the_rest() {
    run_test(async {
        let author = Author::of_type(&[
            FieldDefinition::new(
                "field_summary",
                FieldType::Text {
                    max_length: Some(200),
                },
            )
            .label("Summary"),
            image_field(),
            FieldDefinition::new("field_gallery", FieldType::File)
                .label("Gallery")
                .cardinality(-1),
            FieldDefinition::new("field_year", FieldType::Integer).label("Year"),
        ])
        .await;
        let uri = format!("/item/add/{}", author.item_type);
        let html = author.open(&uri).await;
        let (lead, work) = (png(2), png(3));
        let lead_file = author.upload(&html, &lead).await;
        // An upload spends the page's token; a script takes the next one from
        // the answer, and this takes it from the page opened again.
        let again = author.open(&uri).await;
        let work_file = author.upload(&again, &work).await;
        let item = author
            .publish(
                &uri,
                &html,
                "Several fields",
                &[
                    ("field_summary", "Boats at the quay"),
                    ("field_image", &lead_file),
                    ("field_gallery[0]", &work_file),
                    ("field_year", "1998"),
                ],
            )
            .await;

        let stored = author.stored(item).await;
        assert_eq!(stored["field_summary"], json!("Boats at the quay"));
        assert_eq!(stored["field_image"], json!(lead_file));
        assert_eq!(stored["field_gallery"], json!([work_file]));
        assert_eq!(stored["field_year"], json!(1998));
        author.assert_seen(item, &lead_file, &lead).await;
        author.assert_seen(item, &work_file, &work).await;
    });
}

#[test]
fn an_image_added_by_an_edit_is_on_the_published_page() {
    run_test(async {
        let author = Author::of_type(&[image_field()]).await;
        let add = format!("/item/add/{}", author.item_type);
        let html = author.open(&add).await;
        let item = author
            .publish(&add, &html, "No image yet", &[("field_image", "")])
            .await;
        assert_eq!(author.stored(item).await["field_image"], json!(""));

        let edit = format!("/item/{item}/edit");
        let html = author.open(&edit).await;
        let data = png(4);
        let file = author.upload(&html, &data).await;
        let edited = author
            .publish(&edit, &html, "An image now", &[("field_image", &file)])
            .await;

        assert_eq!(edited, item, "the same item");
        assert_eq!(author.stored(item).await["field_image"], json!(file));
        author.assert_seen(item, &file, &data).await;
    });
}
