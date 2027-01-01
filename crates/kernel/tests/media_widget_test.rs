// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Media field's widget without JavaScript (BG15 part 11).
//!
//! On an item's form each Media field is a select of the media chosen, a
//! search ("Find media", then "Show older") that offers others without losing
//! anything typed, and an upload that makes the media item in the save's own
//! transaction, its alternative text asked for beside it. Every post here is
//! what a browser with no script sends.
//!
//! The tests share one site of their own, on a scratch database dropped when
//! the process exits, and one has a second site for its many rows; the stored
//! files are removed by the test that made them.
//!
//! Requires Postgres and Redis.

mod common;

use std::sync::{Arc, Mutex, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use sqlx::Connection;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, CreateItemType, ItemType};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The type every test writes: `field_photos` takes two images, `field_one`
/// one image or document, `field_any` any number of any type, `field_note` is
/// a text.
const POST: &str = "bg15l_post";
/// Its one field, a Media field, must have a value.
const COVER: &str = "bg15l_cover";
/// One Media field, of images.
const ONE: &str = "bg15l_one";
/// Three Media fields, of images, of documents and of any type, and a File
/// field.
const MANY: &str = "bg15l_many";
/// One Media field, of remote videos, which no file makes.
const VIDEO: &str = "bg15l_video";
/// Must be previewed before it is saved.
const CHECKED: &str = "bg15l_checked";
/// Its Media field shows only while `field_with` is checked.
const OPENED: &str = "bg15l_opened";

// =============================================================================
// The sites
// =============================================================================

/// The site the tests share.
fn site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    on(&SITE)
}

/// The site with thousands of media items.
fn large_site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    on(&SITE)
}

fn on(cell: &'static OnceLock<TestApp>) -> &'static TestApp {
    // The binary's one global subscriber: a scoped one can miss the first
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
            tracing_subscriber::registry().with(KeepStatements.with_filter(capturing)),
        )
        .expect("the only subscriber in this binary");
    });
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_site()))
            .join()
            .expect("the site was not built")
    })
}

async fn build_site() -> TestApp {
    let db = common::migrated_db::migrated_scratch_db("mediawidget").await;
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

    let media = |name: &str, label: &str, cardinality: i32, types: Value| {
        json!({
            "field_name": name, "label": label, "field_type": "Media",
            "cardinality": cardinality, "settings": { "media_types": types }
        })
    };
    let note = json!({
        "field_name": "field_note", "label": "Note",
        "field_type": { "Text": { "max_length": null } }
    });
    let mut cover = media("field_cover", "Cover", 1, json!(["image"]));
    cover["required"] = json!(true);
    let images = || media("field_photos", "Photos", 2, json!(["image"]));
    let mut opened = images();
    opened["settings"]["visible_when"] = json!({ "field": "field_with", "equals": "1" });
    let with =
        json!({ "field_name": "field_with", "label": "With photos", "field_type": "Boolean" });
    let file = json!({ "field_name": "field_file", "label": "File", "field_type": "File" });
    for (name, fields) in [
        (
            POST,
            json!([
                note,
                media("field_photos", "Photos", 2, json!(["image"])),
                media("field_one", "Lead", 1, json!(["image", "document"])),
                media("field_any", "Attachments", -1, json!([])),
            ]),
        ),
        (COVER, json!([cover])),
        (ONE, json!([images()])),
        (
            MANY,
            json!([
                images(),
                media("field_paper", "Papers", 2, json!(["document"])),
                media("field_any", "Attachments", -1, json!([])),
                file,
            ]),
        ),
        (
            VIDEO,
            json!([media("field_video", "Video", 1, json!(["remote_video"]))]),
        ),
        (CHECKED, json!([images()])),
        (OPENED, json!([with, opened])),
    ] {
        let mut settings = json!({ "fields": fields });
        if name == CHECKED {
            settings["preview_mode"] = json!("required");
        }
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
                kind: "content".to_string(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("create {name}: {e:#}"));
    }
    // The site's own field on its menu links.
    sqlx::query(
        "UPDATE item_type SET settings = jsonb_set(settings, '{fields}', \
                                                   settings->'fields' || $1) \
         WHERE type = 'menu_link'",
    )
    .bind(media("field_icon", "Icon", 1, json!(["image"])))
    .execute(&app.db)
    .await
    .expect("add a field to menu links");
    app.state.content_types().reload_from_db().await.unwrap();
    // Images are held to less than the other files.
    sqlx::query(
        "INSERT INTO site_config (tenant_id, key, value) VALUES ($1, 'upload_limits', $2) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(DEFAULT_TENANT_ID)
    .bind(json!({ "types": { "image": 1024 * 1024 } }))
    .execute(&app.db)
    .await
    .expect("limit the size of images");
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

/// What `run` answers, and the statements it ran.
async fn statements_of<F: Future>(run: F) -> (F::Output, Vec<String>) {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let out = Box::pin(STATEMENTS_OF.scope(kept.clone(), run)).await;
    let kept = kept.lock().unwrap().clone();
    (out, kept)
}

/// What `run` answers, and the statements it ran that read media items.
async fn media_statements_of<F: Future>(run: F) -> (F::Output, Vec<String>) {
    let (out, mut kept) = statements_of(run).await;
    kept.retain(|s| s.contains("kind = 5"));
    (out, kept)
}

// =============================================================================
// What a test makes
// =============================================================================

/// A title or word of this call alone.
fn own(label: &str) -> String {
    format!("{label}{}", Uuid::now_v7().simple())
}

fn png() -> Vec<u8> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([30, 90, 200])))
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encode a PNG");
    png.into_inner()
}

const PDF: &[u8] = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

/// A media item of `item_type` named `title`, made at `created`: a row alone,
/// written through the item's triggers, so its words are found.
async fn media(app: &TestApp, item_type: &str, title: &str, author: Uuid, created: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, kind, title, author_id, status, created, changed, fields, \
                           item_group_id, stage_id) \
         VALUES ($1, $2, 5, $3, $4, 1, $5, $5, '{\"decorative\": true}', $1, $6)",
    )
    .bind(id)
    .bind(item_type)
    .bind(title)
    .bind(author)
    .bind(created)
    .bind(LIVE_STAGE_ID)
    .execute(&app.db)
    .await
    .expect("a media item");
    id
}

/// Remove the files whose name holds `word`, rows and bytes, when the test
/// ends.
fn forget_files(app: &'static TestApp, word: &str) {
    let word = word.to_string();
    defer_cleanup(move || async move {
        for (id, _, _) in files_named(app, &word).await {
            let _ = app.state.files().delete(id).await;
        }
    });
}

/// The files whose name holds `word`: id, media item and status.
async fn files_named(app: &TestApp, word: &str) -> Vec<(Uuid, Option<Uuid>, i16)> {
    sqlx::query_as("SELECT id, media_id, status FROM file_managed WHERE filename LIKE $1")
        .bind(format!("%{word}%"))
        .fetch_all(&app.db)
        .await
        .unwrap()
}

/// The items whose title holds `word`: id, type, status and fields.
async fn items_named(app: &TestApp, word: &str) -> Vec<(Uuid, String, i16, Value)> {
    sqlx::query_as("SELECT id, type, status, fields FROM item WHERE title LIKE $1 ORDER BY id")
        .bind(format!("%{word}%"))
        .fetch_all(&app.db)
        .await
        .unwrap()
}

/// The one item titled `title`.
async fn saved(app: &TestApp, title: &str) -> (Uuid, Value) {
    let found = items_named(app, title).await;
    assert_eq!(found.len(), 1, "one item titled {title}: {found:?}");
    (found[0].0, found[0].3.clone())
}

/// Whether the reference index says `source` uses `target` in `field`.
async fn uses(app: &TestApp, source: Uuid, target: Uuid, field: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM item_reference \
                        WHERE source_id = $1 AND target_id = $2 AND field = $3)",
    )
    .bind(source)
    .bind(target)
    .bind(field)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

async fn admin(app: &TestApp) -> String {
    common::owned_login(app, "bg15l", true).await.1
}

/// Make `stage` the stage the session of `cookies` works in, as the stage
/// switcher does.
async fn work_in(app: &TestApp, cookies: &str, stage: Uuid) {
    let html = page(app, "/user/profile", cookies).await;
    let meta = &html[html.find("name=\"csrf-token\"").expect("a token")..];
    let request = Request::post("/admin/stage/switch")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-csrf-token", meta.split('"').nth(3).unwrap())
        .body(Body::from(json!({ "stage_id": stage }).to_string()))
        .unwrap();
    let (status, body) = answer(app, request, cookies).await;
    assert!(status.is_success(), "{status} {body}");
}

// =============================================================================
// Forms, as a browser with no script reads and sends them
// =============================================================================

async fn answer(app: &TestApp, request: Request<Body>, cookies: &str) -> (StatusCode, String) {
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn page(app: &TestApp, url: &str, cookies: &str) -> String {
    let request = Request::get(url).body(Body::empty()).unwrap();
    let (status, body) = answer(app, request, cookies).await;
    assert_eq!(status, StatusCode::OK, "GET {url}: {body}");
    body
}

/// One file a form sends.
struct File<'a> {
    input: &'a str,
    name: &'a str,
    mime: &'a str,
    bytes: Vec<u8>,
}

fn photo<'a>(input: &'a str, name: &'a str) -> File<'a> {
    File {
        input,
        name,
        mime: "image/png",
        bytes: png(),
    }
}

/// Post `pairs` and `files` to the form at `url`, with the hidden inputs of
/// `html`, encoded as that form says it is.
async fn submit(
    app: &TestApp,
    url: &str,
    cookies: &str,
    html: &str,
    pairs: &[(&str, &str)],
    files: Vec<File<'_>>,
) -> (StatusCode, String) {
    assert!(
        unescape(html).contains("enctype=\"multipart/form-data\""),
        "the form at {url} offers no upload: it is not sent in parts"
    );
    const BOUNDARY: &str = "bg15l-boundary";
    let mut body = Vec::new();
    let hidden = ["_token", "_form_build_id"]
        .into_iter()
        .filter_map(|name| Some((name.to_string(), common::input_value_in(html, name)?)));
    let sent = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    for (name, value) in hidden.chain(sent) {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    for file in files {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\n\
                 Content-Type: {}\r\n\r\n",
                file.input, file.name, file.mime
            )
            .as_bytes(),
        );
        body.extend_from_slice(&file.bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    let request = Request::post(url)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    answer(app, request, cookies).await
}

fn unescape(text: &str) -> String {
    text.replace("&#x2F;", "/")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

/// The value of `name` in one tag.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    let end = tag[at..].find('"')? + at;
    Some(unescape(&tag[at..end]))
}

/// The tag of the control posting `name`, or `None`. A template may break a
/// tag over several lines.
fn control(html: &str, name: &str) -> Option<String> {
    let at = html.find(&format!("name=\"{name}\""))?;
    let start = html[..at].rfind('<')?;
    let end = html[at..].find('>')? + at;
    Some(
        html[start..end]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// One choice of a select: its value, its words and whether it is selected.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    value: String,
    text: String,
    selected: bool,
}

/// The choices of the select posting `name` on `html`, but the empty one.
fn choices(html: &str, name: &str) -> Vec<Choice> {
    let at = html
        .find(&format!("name=\"{name}\""))
        .unwrap_or_else(|| panic!("no select {name} on the form: {html}"));
    let end = at + html[at..].find("</select>").expect("a select");
    html[at..end]
        .split("<option")
        .skip(1)
        .map(|option| {
            let close = option.find('>').unwrap();
            let words = &option[close + 1..option.find("</option>").unwrap()];
            Choice {
                value: attribute(&option[..close], "value").unwrap_or_default(),
                text: unescape(words.trim()),
                selected: option[..close].contains(" selected"),
            }
        })
        .filter(|choice| !choice.value.is_empty())
        .collect()
}

/// The ids `choices` offers, in order.
fn ids(choices: &[Choice]) -> Vec<String> {
    choices.iter().map(|c| c.value.clone()).collect()
}

/// The refusal the input `name` says is its own: the text of the element of the
/// page its `aria-describedby` names that is an error, right beside it.
fn error_beside(html: &str, name: &str) -> String {
    let tag = control(html, name).unwrap_or_else(|| panic!("no input {name}: {html}"));
    assert!(tag.contains("aria-invalid=\"true\""), "{tag}");
    let described = attribute(&tag, "aria-describedby").unwrap_or_else(|| panic!("{tag}"));
    let id = described
        .split_whitespace()
        .find(|id| id.contains("error"))
        .unwrap_or_else(|| panic!("no error is linked to {tag}"));
    let at = html
        .find(&format!("id=\"{id}\""))
        .unwrap_or_else(|| panic!("the page has no {id}"));
    let start = html[..at].rfind('<').unwrap();
    let input = html.find(&format!("name=\"{name}\"")).unwrap();
    let (from, to) = (start.min(input), start.max(input));
    assert_eq!(
        html[from..to].matches("form-item__label").count(),
        0,
        "another field stands between the input and its error"
    );
    let text = &html[at + html[at..].find('>').unwrap() + 1..];
    let end = text.find("</div>").unwrap_or(usize::MAX);
    let end = end.min(text.find("</p>").unwrap_or(usize::MAX));
    unescape(&text[..end])
}

/// Both forms of an item: the site's own and the admin's.
const FORMS: [&str; 2] = ["/item/add/", "/admin/content/add/"];

// =============================================================================
// Upload on submit
// =============================================================================

/// A file and its alternative text, sent with the item, become a media item the
/// item names; both forms, a new item and one that is edited.
#[test]
fn an_upload_becomes_a_media_item_the_item_uses() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        for form in FORMS {
            let word = own("harbour");
            forget_files(app, &word);
            let name = format!("{word}.png");
            let title = own("bg15lpost");
            let url = format!("{form}{POST}");
            let html = page(app, &url, &cookies).await;
            let (status, body) = submit(
                app,
                &url,
                &cookies,
                &html,
                &[
                    ("title", &title),
                    ("status", "1"),
                    ("field_photos--alt", "Boats at dawn"),
                ],
                vec![photo("field_photos--upload", &name)],
            )
            .await;
            assert!(status.is_redirection(), "{form}: {status} {body}");

            let (id, fields) = saved(app, &title).await;
            let made = items_named(app, &word).await;
            assert_eq!(made.len(), 1, "one media item: {made:?}");
            let (media, item_type, media_status, media_fields) = &made[0];
            assert_eq!((item_type.as_str(), *media_status), ("image", 1));
            assert_eq!(media_fields["alt"], "Boats at dawn");
            assert_eq!(media_fields["width"], 8, "its metadata is written");
            assert_eq!(fields["field_photos"], json!([media.to_string()]));
            assert!(uses(app, id, *media, "field_photos").await);
            let files = files_named(app, &word).await;
            assert_eq!(files.len(), 1);
            assert_eq!((files[0].1, files[0].2), (Some(*media), 1), "kept, and its");
            assert_eq!(media_fields["file"], files[0].0.to_string());

            // The item is edited: a document joins the image in another field.
            let url = if form.starts_with("/admin") {
                format!("/admin/content/{id}/edit")
            } else {
                format!("/item/{id}/edit")
            };
            let html = page(app, &url, &cookies).await;
            let paper = own("chart");
            forget_files(app, &paper);
            let (status, body) = submit(
                app,
                &url,
                &cookies,
                &html,
                &[
                    ("title", &title),
                    ("_status_rendered", "1"),
                    ("status", "1"),
                    ("field_photos[]", &media.to_string()),
                ],
                vec![File {
                    input: "field_one--upload",
                    name: &format!("{paper}.pdf"),
                    mime: "application/pdf",
                    bytes: PDF.to_vec(),
                }],
            )
            .await;
            assert!(status.is_redirection(), "{url}: {status} {body}");
            let (_, fields) = saved(app, &title).await;
            let made = items_named(app, &paper).await;
            assert_eq!(made.len(), 1);
            assert_eq!(made[0].1, "document", "the type that takes the file");
            assert_eq!(fields["field_one"], json!(made[0].0.to_string()));
            assert_eq!(fields["field_photos"], json!([media.to_string()]));
        }
    });
}

/// A published image with no alternative text brings the form back, the rule's
/// words beside the input that lacks them, and saves nothing: no item, no media
/// item, no file. Marked decorative, or said, it is saved.
#[test]
fn an_image_without_alternative_text_is_refused_beside_its_input() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        for form in FORMS {
            let word = own("cliff");
            forget_files(app, &word);
            let name = format!("{word}.png");
            let title = own("bg15lpost");
            let url = format!("{form}{POST}");
            let html = page(app, &url, &cookies).await;
            let (status, body) = submit(
                app,
                &url,
                &cookies,
                &html,
                &[
                    ("title", &title),
                    ("status", "1"),
                    ("field_note", "Kept words"),
                ],
                vec![photo("field_photos--upload", &name)],
            )
            .await;
            assert!(!status.is_redirection(), "{form}: {status}");
            let error = error_beside(&body, "field_photos--alt");
            assert!(
                error.contains("is required when"),
                "the image rule's words: {error}"
            );
            assert!(items_named(app, &title).await.is_empty(), "no item");
            assert!(items_named(app, &word).await.is_empty(), "no media item");
            assert!(files_named(app, &word).await.is_empty(), "no file");
            let note = control(&body, "field_note").unwrap();
            assert_eq!(attribute(&note, "value").as_deref(), Some("Kept words"));
            assert!(
                body.contains("Choose the file again"),
                "a browser does not send the file twice: {body}"
            );

            let (status, body) = submit(
                app,
                &url,
                &cookies,
                &body,
                &[
                    ("title", &title),
                    ("status", "1"),
                    ("field_photos--decorative", "1"),
                ],
                vec![photo("field_photos--upload", &name)],
            )
            .await;
            assert!(status.is_redirection(), "decorative: {status} {body}");
            assert_eq!(items_named(app, &word).await[0].3["decorative"], true);
        }
    });
}

/// The media item is made in the item's own transaction: a save refused for
/// something else, found only when it is written, leaves no media item and no
/// file.
#[test]
fn a_refused_save_makes_no_media_item() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let url = format!("/item/add/{POST}");
        let address = format!("/{}", own("bg15l-taken"));
        let html = page(app, &url, &cookies).await;
        let first = own("bg15lfirst");
        let pairs = [("title", first.as_str()), ("url_alias", address.as_str())];
        let (status, body) = submit(app, &url, &cookies, &html, &pairs, vec![]).await;
        assert!(status.is_redirection(), "{status} {body}");

        let word = own("meadow");
        forget_files(app, &word);
        let html = page(app, &url, &cookies).await;
        let second = own("bg15lsecond");
        let (status, body) = submit(
            app,
            &url,
            &cookies,
            &html,
            &[
                ("title", &second),
                ("url_alias", &address),
                ("field_photos--alt", "A meadow"),
            ],
            vec![photo("field_photos--upload", &format!("{word}.png"))],
        )
        .await;
        assert!(!status.is_redirection(), "the address is taken: {status}");
        assert!(items_named(app, &second).await.is_empty());
        assert!(items_named(app, &word).await.is_empty(), "{body}");
        assert!(files_named(app, &word).await.is_empty());
        let alt = control(&body, "field_photos--alt").unwrap();
        assert_eq!(attribute(&alt, "value").as_deref(), Some("A meadow"));
    });
}

/// A required field is answered by an upload alone, and a file its field does
/// not take is refused beside the upload.
#[test]
fn an_upload_answers_a_required_field_and_only_with_a_type_it_takes() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let url = format!("/item/add/{COVER}");
        let word = own("cover");
        forget_files(app, &word);
        let title = own("bg15lcover");

        let html = page(app, &url, &cookies).await;
        let pairs = [("title", title.as_str()), ("field_cover--alt", "A cover")];
        let (status, body) = submit(app, &url, &cookies, &html, &pairs, vec![]).await;
        assert!(!status.is_redirection());
        assert!(error_beside(&body, "field_cover").contains("required"));

        let paper = File {
            input: "field_cover--upload",
            name: &format!("{word}.pdf"),
            mime: "application/pdf",
            bytes: PDF.to_vec(),
        };
        let (status, body) = submit(app, &url, &cookies, &body, &pairs, vec![paper]).await;
        assert!(!status.is_redirection());
        assert!(!error_beside(&body, "field_cover--upload").is_empty());
        assert!(files_named(app, &word).await.is_empty());

        let file = photo("field_cover--upload", &word);
        let name = format!("{word}.png");
        let file = File {
            name: &name,
            ..file
        };
        let (status, body) = submit(app, &url, &cookies, &body, &pairs, vec![file]).await;
        assert!(status.is_redirection(), "{status} {body}");
        let (_, fields) = saved(app, &title).await;
        let made = items_named(app, &word).await;
        assert_eq!(fields["field_cover"], json!(made[0].0.to_string()));
    });
}

/// Who may not create media is offered no upload, and one sent anyway is
/// refused. Who may not publish makes an unpublished media item, which needs no
/// alternative text yet.
#[test]
fn an_upload_asks_for_the_right_to_create_media() {
    run_test(async {
        let app = site();
        let create = format!("create {POST} content");
        let grants = ["access content", create.as_str(), "edit own content"];
        let (_, without) = common::user_holding(app, "bg15l", &grants).await;
        let (_, with) =
            common::user_holding(app, "bg15l", &[&grants[..], &["create media"]].concat()).await;
        let url = format!("/item/add/{POST}");
        let word = own("orchard");
        forget_files(app, &word);
        let name = format!("{word}.png");

        // The other's form is sent in parts, so its page tells the two apart.
        let html = page(app, &url, &with).await;
        let bare = page(app, &url, &without).await;
        assert!(control(&html, "field_photos--upload").is_some());
        assert!(control(&bare, "field_photos--upload").is_none());
        assert!(control(&bare, "field_photos--find").is_some(), "{bare}");

        let title = own("bg15lforged");
        let forged = format!("{bare}<form enctype=\"multipart/form-data\">");
        let pairs = [("title", title.as_str())];
        let file = photo("field_photos--upload", &name);
        let (status, _) = submit(app, &url, &without, &forged, &pairs, vec![file]).await;
        assert!(!status.is_redirection(), "{status}");
        assert!(items_named(app, &title).await.is_empty());
        assert!(files_named(app, &word).await.is_empty());

        let title = own("bg15ldraft");
        let pairs = [("title", title.as_str())];
        let file = photo("field_photos--upload", &name);
        let (status, body) = submit(app, &url, &with, &html, &pairs, vec![file]).await;
        assert!(status.is_redirection(), "{status} {body}");
        assert_eq!(items_named(app, &word).await[0].2, 0, "unpublished");
    });
}

/// An edit made in a stage makes its media item with the stage's revision, and
/// Live keeps what it had.
#[test]
fn an_upload_in_a_stage_goes_with_the_stages_revision() {
    run_test(async {
        let app = site();
        let title = own("bg15lstage");
        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: POST.to_string(),
                    title: title.clone(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: None,
                    log: None,
                },
                &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
            )
            .await
            .unwrap();
        let stage = common::create_test_stage(app, "bg15l").await;
        let cookies = admin(app).await;
        let word = own("glacier");
        forget_files(app, &word);
        let url = format!("/item/{}/edit", item.id);
        let html = page(app, &url, &cookies).await;
        // The session works in the stage from here on.
        work_in(app, &cookies, stage).await;
        let (status, body) = submit(
            app,
            &url,
            &cookies,
            &html,
            &[
                ("title", &title),
                ("_status_rendered", "1"),
                ("status", "1"),
                ("field_photos--alt", "Ice"),
            ],
            vec![photo("field_photos--upload", &format!("{word}.png"))],
        )
        .await;
        assert!(status.is_redirection(), "{status} {body}");
        let made = items_named(app, &word).await;
        assert_eq!(made.len(), 1, "one media item");
        let live: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(item.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(live.get("field_photos"), None, "Live is as it was");
        let staged: Value = sqlx::query_scalar(
            "SELECT r.fields FROM stage_item_revision p JOIN item_revision r ON r.id = p.revision_id \
             WHERE p.item_id = $1 AND p.stage_id = $2",
        )
        .bind(item.id)
        .bind(stage)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(staged["field_photos"], json!([made[0].0.to_string()]));
    });
}

// =============================================================================
// Cardinality
// =============================================================================

/// A field of one, of two and of any number each takes what it has room for,
/// chosen and uploaded together, and refuses one more in the field's own words.
#[test]
fn every_cardinality_takes_what_it_has_room_for() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let word = own("ridge");
        forget_files(app, &word);
        let name = format!("{word}.png");
        let mut chosen = Vec::new();
        for n in 0..3 {
            chosen.push(
                media(app, "image", &own("bg15lroom"), Uuid::nil(), 1000 + n)
                    .await
                    .to_string(),
            );
        }
        let url = format!("/item/add/{POST}");
        // The field, its select's name, how many are chosen beside the upload,
        // and what it answers when that is one too many.
        for (field, select, beside, refusal) in [
            ("field_one", "field_one", 0, None),
            (
                "field_one",
                "field_one",
                1,
                Some("Lead allows at most 1 value"),
            ),
            ("field_photos", "field_photos[]", 1, None),
            (
                "field_photos",
                "field_photos[]",
                2,
                Some("Photos allows at most 2 values"),
            ),
            ("field_any", "field_any[]", 3, None),
        ] {
            let html = page(app, &url, &cookies).await;
            let multiple = control(&html, select).unwrap().contains(" multiple");
            assert_eq!(multiple, select.ends_with("[]"), "{field}");
            let title = own("bg15lroom");
            let alt = format!("{field}--alt");
            let mut pairs = vec![("title", title.as_str()), (alt.as_str(), "A ridge")];
            pairs.extend(chosen[..beside].iter().map(|id| (select, id.as_str())));
            let input = format!("{field}--upload");
            let file = photo(&input, &name);
            let (status, body) = submit(app, &url, &cookies, &html, &pairs, vec![file]).await;
            match refusal {
                None => {
                    assert!(status.is_redirection(), "{field} {beside}: {status} {body}");
                    let (_, fields) = saved(app, &title).await;
                    let held = match &fields[field] {
                        Value::Array(held) => held.len(),
                        held => usize::from(held.is_string()),
                    };
                    assert_eq!(held, beside + 1, "{field}: {fields}");
                }
                Some(words) => {
                    assert!(!status.is_redirection(), "{field} {beside}");
                    let said = error_beside(&body, select);
                    assert!(said.contains(words), "{said}");
                    assert!(items_named(app, &title).await.is_empty());
                    let kept: Vec<Choice> = choices(&body, select)
                        .into_iter()
                        .filter(|c| c.selected)
                        .collect();
                    assert_eq!(ids(&kept), chosen[..beside], "the choice is kept");
                }
            }
        }
        // One file for each save that went through.
        assert_eq!(files_named(app, &word).await.len(), 3);
    });
}

/// A tool call that makes a media item for one field cannot put it into another
/// that does not take its type.
#[test]
fn an_uploaded_media_item_goes_only_into_fields_that_take_its_type() {
    run_test(async {
        use trovato_kernel::tools::{Channel, Mode, Principal, invoke};
        let app = site();
        let create = format!("create {MANY} content");
        let rights = ["access content", create.as_str(), "create media"];
        let (user, _) = common::user_holding(app, "bg15l", &rights).await;
        let word = own("bg15lboth");
        forget_files(app, &word);
        let files = app.state.files();
        let file = files
            .upload(user, &format!("{word}.png"), "image/png", &png())
            .await
            .expect("store a file");
        let who = Principal::session(user);
        let call = |title: String, fields: Value, id: Uuid| {
            let call = json!({
                "content_type": MANY, "title": title, "fields": fields,
                "uploads": [{ "field": "field_photos", "id": id, "file": file.id,
                              "media_type": "image", "name": format!("{word}.png"),
                              "alt": "A blue square" }]
            });
            invoke(
                &app.state,
                &who,
                Channel::Form,
                "item_create",
                call,
                Mode::Execute,
            )
        };
        let id = Uuid::now_v7();
        let refused = call(
            format!("{word} page"),
            json!({ "field_photos": [id], "field_paper": [id] }),
            id,
        )
        .await
        .expect_err("an image is no document");
        assert!(
            format!("{refused:?}").contains("this field takes: document"),
            "{refused:?}"
        );
        assert!(items_named(app, &word).await.is_empty(), "nothing is made");

        let id = Uuid::now_v7();
        call(
            format!("{word} page"),
            json!({ "field_photos": [id], "field_any": [id] }),
            id,
        )
        .await
        .unwrap_or_else(|e| panic!("both take an image: {e:?}"));
        assert_eq!(items_named(app, &word).await.len(), 2);
    });
}

// =============================================================================
// The select and the search
// =============================================================================

/// The first page of a form reads the media chosen and nothing else, in one
/// statement for all its Media fields; a new item's form, with none chosen,
/// reads none.
#[test]
fn a_form_of_three_media_fields_reads_them_in_one_statement() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let mut held = Vec::new();
        for n in 0..4 {
            let title = own("bg15lheld");
            let kind = if n == 3 { "document" } else { "image" };
            let id = media(app, kind, &title, Uuid::nil(), 2000 + n).await;
            held.push((id.to_string(), title));
        }
        let title = own("bg15lform");
        let url = format!("/item/add/{POST}");
        let (html, reads) = media_statements_of(page(app, &url, &cookies)).await;
        assert!(reads.is_empty(), "nothing is chosen: {reads:#?}");
        for select in ["field_photos[]", "field_one", "field_any[]"] {
            assert!(choices(&html, select).is_empty(), "{select} offers none");
        }
        let pairs = [
            ("title", title.as_str()),
            ("field_photos[]", held[0].0.as_str()),
            ("field_photos[]", held[1].0.as_str()),
            ("field_one", held[2].0.as_str()),
            ("field_any[]", held[3].0.as_str()),
        ];
        let (status, body) = submit(app, &url, &cookies, &html, &pairs, vec![]).await;
        assert!(status.is_redirection(), "{status} {body}");
        let (id, _) = saved(app, &title).await;

        for url in [
            format!("/item/{id}/edit"),
            format!("/admin/content/{id}/edit"),
        ] {
            let (html, reads) = media_statements_of(page(app, &url, &cookies)).await;
            assert_eq!(reads.len(), 1, "{url}: {reads:#?}");
            for (select, want) in [
                ("field_photos[]", &held[..2]),
                ("field_one", &held[2..3]),
                ("field_any[]", &held[3..]),
            ] {
                let offered = choices(&html, select);
                assert_eq!(offered.len(), want.len(), "the chosen alone: {offered:?}");
                for (choice, (id, name)) in offered.iter().zip(want) {
                    assert_eq!((&choice.value, &choice.text), (id, name));
                    assert!(choice.selected);
                }
            }
        }
    });
}

/// How large a file may be is read once for a form, whether it has one Media
/// field or three and a File field, and not at all where no field takes a file.
/// These reads are cached nowhere, so no other test changes their number.
#[test]
fn a_form_reads_the_size_limit_once_and_only_for_a_field_that_takes_a_file() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        for (item_type, times) in [(ONE, 1), (MANY, 1), (VIDEO, 0)] {
            let url = format!("/item/add/{item_type}");
            let (_, all) = statements_of(page(app, &url, &cookies)).await;
            // The limit of a person is that of their roles.
            let limits = all
                .iter()
                .filter(|s| s.contains("machine_name FROM roles r JOIN user_roles"))
                .count();
            assert_eq!(limits, times, "{item_type}: {all:#?}");
            let media = all.iter().filter(|s| s.contains("kind = 5")).count();
            assert_eq!(media, 0, "{item_type}, nothing chosen: {all:#?}");
        }
    });
}

/// Each field says how large a file of the types it takes may be.
#[test]
fn the_size_beside_an_upload_is_that_of_the_types_the_field_takes() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let html = page(app, &format!("/item/add/{MANY}"), &cookies).await;
        let said = |field: &str| {
            let at = html.find(&format!("name=\"{field}--upload\"")).unwrap();
            let line = &html[at + html[at..].find("A file may have up to").unwrap()..];
            line[..line.find('<').unwrap()].to_string()
        };
        assert_eq!(said("field_photos"), "A file may have up to 1 MiB.");
        assert_ne!(said("field_paper"), said("field_photos"));
        assert_eq!(said("field_any"), said("field_paper"));
    });
}

/// A stored media item the editor has taken out of the choice is not put back by
/// a search it does not match.
#[test]
fn a_search_does_not_bring_back_what_was_left_out() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let stored = media(app, "image", &own("bg15lout"), Uuid::nil(), 3500)
            .await
            .to_string();
        let title = own("bg15lleft");
        let url = format!("/item/add/{POST}");
        let html = page(app, &url, &cookies).await;
        let pairs = [
            ("title", title.as_str()),
            ("field_photos[]", &stored),
            ("field_one", &stored),
        ];
        submit(app, &url, &cookies, &html, &pairs, vec![]).await;
        let (id, _) = saved(app, &title).await;
        for url in [
            format!("/item/{id}/edit"),
            format!("/admin/content/{id}/edit"),
        ] {
            let html = page(app, &url, &cookies).await;
            let words = own("nothing");
            let pairs = [
                ("title", title.as_str()),
                ("field_one", ""),
                ("field_photos--words", &words),
                ("field_photos--find", ""),
            ];
            let (status, body) = submit(app, &url, &cookies, &html, &pairs, vec![]).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(
                choices(&body, "field_photos[]").is_empty(),
                "{:?}",
                choices(&body, "field_photos[]")
            );
            // The field not searched still lists it, to be chosen again.
            let one = choices(&body, "field_one");
            assert_eq!(ids(&one), [stored.as_str()]);
            assert!(!one[0].selected && one[0].text != stored, "{one:?}");
        }
    });
}

/// A search on a form made under a preview keeps what the preview allowed, for
/// that item alone: sent to another item's form it offers no Save.
#[test]
fn a_preview_of_one_item_allows_no_save_of_another() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        for form in FORMS {
            let add = format!("{form}{CHECKED}");
            let mut edits = Vec::new();
            for _ in 0..2 {
                let title = own("bg15lchecked");
                let html = page(app, &add, &cookies).await;
                let previewed = [("title", title.as_str()), ("preview", "1")];
                let (_, html) = submit(app, &add, &cookies, &html, &previewed, vec![]).await;
                let (status, body) =
                    submit(app, &add, &cookies, &html, &[("title", &title)], vec![]).await;
                assert!(status.is_redirection(), "{status} {body}");
                let (id, _) = saved(app, &title).await;
                edits.push(if form.starts_with("/admin") {
                    format!("/admin/content/{id}/edit")
                } else {
                    format!("/item/{id}/edit")
                });
            }
            let previewed = [("title", "Seen"), ("preview", "1")];
            let search = [("title", "Unseen"), ("field_photos--find", "")];
            let html = page(app, &edits[0], &cookies).await;
            let (_, under) = submit(app, &edits[0], &cookies, &html, &previewed, vec![]).await;
            let (_, body) = submit(app, &edits[0], &cookies, &under, &search, vec![]).await;
            assert!(control(&body, "op").is_some(), "its own form keeps Save");

            let html = page(app, &edits[0], &cookies).await;
            let (_, under) = submit(app, &edits[0], &cookies, &html, &previewed, vec![]).await;
            let (_, body) = submit(app, &edits[1], &cookies, &under, &search, vec![]).await;
            assert!(control(&body, "op").is_none(), "another's offers none");
            let (_, body) = submit(app, &edits[1], &cookies, &body, &search[..1], vec![]).await;
            assert!(items_named(app, "Unseen").await.is_empty(), "{body}");
        }
    });
}

/// With no script a Media field another field opens is reached by any button
/// that brings the form back: it shows for what was posted.
#[test]
fn a_field_opened_by_another_shows_on_the_form_that_comes_back() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let hidden = |html: &str| {
            let at = html.find("data-visible-when-field=\"field_with\"").unwrap();
            let start = html[..at].rfind('<').unwrap();
            html[start..at + html[at..].find('>').unwrap()].contains(" hidden")
        };
        for form in FORMS {
            let url = format!("{form}{OPENED}");
            let html = page(app, &url, &cookies).await;
            assert!(hidden(&html), "nothing opens it yet");
            let pairs = [("title", "Opened"), ("field_with", "1"), ("preview", "1")];
            let (_, html) = submit(app, &url, &cookies, &html, &pairs, vec![]).await;
            assert!(!hidden(&html), "{html}");
            let pairs = [("title", "Opened"), ("field_photos--find", "")];
            let (_, html) = submit(app, &url, &cookies, &html, &pairs, vec![]).await;
            assert!(hidden(&html), "it is closed again");
        }
    });
}

/// "Find media" brings the form back with every other value as it was, the
/// field's select holding what was chosen and the media of its types that match
/// the words, and no other field's select changed.
#[test]
fn find_media_filters_one_select_and_keeps_the_rest() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let (word, other) = (own("lagoon"), own("desert"));
        let chosen = media(app, "image", &own("bg15lchosen"), Uuid::nil(), 3000).await;
        let first = media(app, "image", &format!("{word} one"), Uuid::nil(), 3001).await;
        let second = media(app, "image", &format!("Blue {word}"), Uuid::nil(), 3002).await;
        media(app, "image", &other, Uuid::nil(), 3003).await;
        let paper = media(app, "document", &format!("{word} map"), Uuid::nil(), 3004).await;
        let (chosen, first, second, paper) = (
            chosen.to_string(),
            first.to_string(),
            second.to_string(),
            paper.to_string(),
        );
        for form in FORMS {
            let url = format!("{form}{POST}");
            let html = page(app, &url, &cookies).await;
            let title = own("bg15lfind");
            let mut pairs = vec![
                ("title", title.as_str()),
                ("field_note", "Half \"written\" & kept"),
                ("field_photos[]", chosen.as_str()),
                ("field_photos--alt", "Words for a file"),
                ("field_photos--words", word.as_str()),
                ("field_photos--find", ""),
            ];
            let (status, body) = submit(app, &url, &cookies, &html, &pairs, vec![]).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(items_named(app, &title).await.is_empty(), "nothing saved");
            let offered = choices(&body, "field_photos[]");
            assert_eq!(
                ids(&offered),
                [chosen.as_str(), second.as_str(), first.as_str()],
                "the chosen, then the newest that match, images alone"
            );
            assert_eq!(
                offered.iter().map(|c| c.selected).collect::<Vec<_>>(),
                [true, false, false]
            );
            assert!(choices(&body, "field_one").is_empty(), "not the other's");
            for (name, value) in &pairs[..5] {
                if name.ends_with("[]") {
                    continue;
                }
                let tag = control(&body, name).unwrap();
                assert_eq!(attribute(&tag, "value").as_deref(), Some(*value), "{name}");
            }

            // Another field is searched: the first keeps what it offered.
            pairs.retain(|(name, _)| *name != "field_photos--find");
            pairs.push(("field_one--words", &word));
            pairs.push(("field_one--find", ""));
            let (_, body) = submit(app, &url, &cookies, &body, &pairs, vec![]).await;
            assert_eq!(choices(&body, "field_photos[]"), offered);
            assert_eq!(
                ids(&choices(&body, "field_one")),
                [paper.as_str(), second.as_str(), first.as_str()],
                "both types it takes, the newest first"
            );

            // So does a form that comes back refused.
            pairs.retain(|(name, _)| *name != "field_one--find" && *name != "title");
            pairs.push(("title", ""));
            let (status, body) = submit(app, &url, &cookies, &body, &pairs, vec![]).await;
            assert!(!status.is_redirection());
            assert_eq!(choices(&body, "field_photos[]"), offered);

            // And what a search offered is saved like any other choice.
            pairs.retain(|(name, _)| *name != "title");
            pairs.push(("title", &title));
            pairs.push(("field_photos[]", &second));
            let (status, body) = submit(app, &url, &cookies, &body, &pairs, vec![]).await;
            assert!(status.is_redirection(), "{status} {body}");
            let (_, fields) = saved(app, &title).await;
            assert_eq!(fields["field_photos"], json!([chosen, second]));
        }
    });
}

/// The form's first button, which a browser presses for Enter in any input,
/// searches when the words of a field are not those last searched for and saves
/// when they are, though "Find media" stands before "Save" in the form.
#[test]
fn the_button_enter_presses_searches_for_new_words_and_saves_otherwise() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let word = own("tundra");
        let found = media(app, "image", &word, Uuid::nil(), 4000).await;
        for form in FORMS {
            let url = format!("{form}{POST}");
            let html = page(app, &url, &cookies).await;
            // The button a browser presses for Enter is the form's first.
            let start = html.find(" enctype=").expect("the item form");
            let first = &html[start + html[start..].find("<button").unwrap()..];
            let first = attribute(&first[..first.find('>').unwrap()], "name").unwrap();
            assert!(!first.contains("--find"), "{first}");

            let title = own("bg15lenter");
            let mut pairs = vec![
                ("title", title.as_str()),
                ("field_photos--words", word.as_str()),
                (first.as_str(), "1"),
            ];
            let (status, body) = submit(app, &url, &cookies, &html, &pairs, vec![]).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(ids(&choices(&body, "field_photos[]")), [found.to_string()]);
            assert!(items_named(app, &title).await.is_empty());

            // The words are the ones already found: Enter saves.
            pairs[0].1 = &title;
            let (status, body) = submit(app, &url, &cookies, &body, &pairs, vec![]).await;
            assert!(status.is_redirection(), "{status} {body}");
            saved(app, &title).await;
        }
    });
}

/// An editor who sees only their own media finds only their own.
#[test]
fn a_search_offers_only_media_the_editor_may_use() {
    run_test(async {
        let app = site();
        let create = format!("create {POST} content");
        let (editor, cookies) =
            common::user_holding(app, "bg15l", &["access content", &create, "create media"]).await;
        let word = own("canyon");
        media(app, "image", &format!("{word} theirs"), Uuid::nil(), 5001).await;
        let mine = media(app, "image", &format!("{word} mine"), editor, 5000).await;
        let url = format!("/item/add/{POST}");
        let html = page(app, &url, &cookies).await;
        let pairs = [
            ("field_photos--words", word.as_str()),
            ("field_photos--find", ""),
        ];
        let (_, body) = submit(app, &url, &cookies, &html, &pairs, vec![]).await;
        assert_eq!(ids(&choices(&body, "field_photos[]")), [mine.to_string()]);
        assert!(!body.contains(&format!("{word} theirs")));
    });
}

/// Two allowed types are one list, the newest of both first, fifty at a time;
/// "Show older" goes on from the last, keeping what is chosen, to the end.
#[test]
fn two_types_are_merged_and_show_older_goes_on() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let word = own("archive");
        let mut newest_first = Vec::new();
        for n in 0..60_i64 {
            // Pairs share a time, so only the id tells them apart.
            let kind = if n % 3 == 0 { "document" } else { "image" };
            let id = media(app, kind, &format!("{word} {n}"), Uuid::nil(), 6000 + n / 2).await;
            newest_first.push((6000 + n / 2, id));
        }
        newest_first.sort();
        newest_first.reverse();
        let want: Vec<String> = newest_first.iter().map(|(_, id)| id.to_string()).collect();

        let url = format!("/item/add/{POST}");
        let html = page(app, &url, &cookies).await;
        let words = ("field_one--words", word.as_str());
        let (_, body) = submit(
            app,
            &url,
            &cookies,
            &html,
            &[words, ("field_one--find", "")],
            vec![],
        )
        .await;
        assert_eq!(ids(&choices(&body, "field_one")), want[..50]);
        assert!(body.contains("There may be more"), "{body}");
        let older = control(&body, "field_one--older").expect("Show older");
        let older = attribute(&older, "value").unwrap();
        // Where it goes on may be a row this editor may not see.
        assert_eq!(older, "1", "the page does not say where it goes on");

        let chosen = want[7].as_str();
        let pairs = [
            words,
            ("field_one", chosen),
            ("field_one--older", older.as_str()),
        ];
        let (_, body) = submit(app, &url, &cookies, &body, &pairs, vec![]).await;
        let offered = choices(&body, "field_one");
        assert_eq!(offered[0].value, chosen, "what is chosen stays");
        assert!(offered[0].selected);
        assert_eq!(ids(&offered[1..]), want[50..]);
        assert!(control(&body, "field_one--older").is_none(), "the end");

        // Words nothing holds: the form says so.
        let nothing = own("nowhere");
        let pairs = [
            ("field_one--words", nothing.as_str()),
            ("field_one--find", ""),
        ];
        let (_, body) = submit(app, &url, &cookies, &body, &pairs, vec![]).await;
        assert!(choices(&body, "field_one").is_empty());
        assert!(body.contains("No media match"), "{body}");
    });
}

/// Hold the lock every change to the item table takes (`gather::field_index`)
/// until the connection is closed: the site builds its field indexes in the
/// background, and a build and a change that wait for each other are a deadlock.
/// Asked for again and again, as the builder does, because a statement that waits
/// is itself something a build waits for.
async fn hold_item_ddl(app: &TestApp) -> sqlx::PgConnection {
    let mut conn = app.db.acquire().await.unwrap().detach();
    while !sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock(209, 0)")
        .fetch_one(&mut conn)
        .await
        .unwrap()
    {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    conn
}

/// A Media field the site adds to its menu links is searched on a link's form as on
/// an item's. A search makes no link, and the form offers no upload.
#[test]
fn a_media_field_of_menu_links_is_searched_on_their_form() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let word = own("harbour");
        let found = media(app, "image", &word, Uuid::nil(), 8000)
            .await
            .to_string();
        let url = "/admin/structure/menus/main/add";
        let html = page(app, url, &cookies).await;
        assert!(choices(&html, "field_icon").is_empty(), "nothing is chosen");
        assert!(control(&html, "field_icon--upload").is_none());
        let post = async |html: &str, more: &[(&str, &str)]| {
            let hidden = ["_token", "_form_build_id"].map(|name| {
                (
                    name,
                    common::input_value_in(html, name).expect("a hidden input"),
                )
            });
            let mut pairs: Vec<(&str, &str)> =
                hidden.iter().map(|(k, v)| (*k, v.as_str())).collect();
            pairs.extend([
                ("title", word.as_str()),
                ("leads", "path"),
                ("path", "/harbour"),
                ("parent_id", ""),
                ("weight", "3"),
            ]);
            pairs.extend(more);
            let request = Request::post(url)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    pairs
                        .iter()
                        .map(|(k, v)| {
                            format!("{}={}", urlencoding::encode(k), urlencoding::encode(v))
                        })
                        .collect::<Vec<_>>()
                        .join("&"),
                ))
                .unwrap();
            answer(app, request, &cookies).await
        };
        let links = async || {
            let all = items_named(app, &word).await;
            all.into_iter()
                .filter(|(_, of, _, _)| of == "menu_link")
                .collect::<Vec<_>>()
        };
        let find = [
            ("field_icon--words", word.as_str()),
            ("field_icon--find", ""),
        ];
        let (status, html) = post(&html, &find).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(ids(&choices(&html, "field_icon")), [found.as_str()]);
        assert_eq!(
            attribute(&control(&html, "path").unwrap(), "value").as_deref(),
            Some("/harbour")
        );
        assert!(links().await.is_empty(), "a search makes no link");

        let (status, body) = post(&html, &[("field_icon", &found)]).await;
        assert!(status.is_redirection(), "{status} {body}");
        let made = links().await;
        assert_eq!(made.len(), 1);
        assert_eq!(made[0].3["field_icon"], json!(found));
    });
}

/// Every node of `plan`, depth first.
fn nodes(plan: &Value, all: &mut Vec<Value>) {
    all.push(plan.clone());
    for child in plan["Plans"].as_array().into_iter().flatten() {
        nodes(child, all);
    }
}

/// Two types with twenty five media items each fill the list exactly: it says
/// there may be more, as every full list does.
#[test]
fn a_list_two_types_fill_exactly_offers_to_go_on() {
    run_test(async {
        let app = site();
        let cookies = admin(app).await;
        let word = own("glacier");
        for n in 0..50_i64 {
            let kind = if n % 2 == 0 { "document" } else { "image" };
            media(app, kind, &format!("{word} {n}"), Uuid::nil(), 7000 + n).await;
        }
        let url = format!("/item/add/{POST}");
        let html = page(app, &url, &cookies).await;
        let words = ("field_one--words", word.as_str());
        let find = [words, ("field_one--find", "")];
        let (_, body) = submit(app, &url, &cookies, &html, &find, vec![]).await;
        assert_eq!(choices(&body, "field_one").len(), 50);
        let older = control(&body, "field_one--older").expect("Show older");
        let older = attribute(&older, "value").unwrap();
        let on = [words, ("field_one--older", older.as_str())];
        let (_, body) = submit(app, &url, &cookies, &body, &on, vec![]).await;
        assert!(
            choices(&body, "field_one").is_empty(),
            "and nothing more is there"
        );
        assert!(control(&body, "field_one--older").is_none());
    });
}

/// On a site of 12,000 media items a search for a word only the oldest holds
/// stops at the bound, says there may be more and goes on where it stopped,
/// reaching it at last. Each search is one statement that reads the index of
/// type and time alone and sorts nothing.
#[test]
fn a_search_reads_a_bounded_part_of_the_index() {
    run_test(async {
        let app = large_site();
        let cookies = admin(app).await;
        let ddl = hold_item_ddl(app).await;
        // The item's own triggers off, as its owner turns them off, with the
        // words they would write given here.
        let mut seed = common::triggers::begin_without_triggers(&app.db, &["item"]).await;
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, tenant_id, kind, stage_id, search_vector) \
             SELECT gen_random_uuid(), CASE WHEN n % 2 = 0 THEN 'image' ELSE 'document' END, \
                    'Media ' || n, $1, 1, 1600000000 + n, 1600000000 + n, 0, 0, '{}', 'en', $2, 5, \
                    $3, to_tsvector('english', CASE WHEN n = 2 THEN 'sextant' ELSE 'plain' END) \
             FROM generate_series(1, 12000) n",
        )
        .bind(Uuid::nil())
        .bind(DEFAULT_TENANT_ID)
        .bind(LIVE_STAGE_ID)
        .execute(&mut *seed)
        .await
        .expect("seed the media");
        common::triggers::commit_with_triggers(seed, &["item"]).await;
        for sql in [
            "ALTER TABLE item SET (autovacuum_enabled = false)",
            "ANALYZE item",
        ] {
            sqlx::query(sql).execute(&app.db).await.expect(sql);
        }
        ddl.close().await.expect("let the index builder go on");

        let url = format!("/item/add/{POST}");
        let mut html = page(app, &url, &cookies).await;
        let mut asked = ("field_one--find", String::new());
        let mut searches = 0;
        loop {
            let pairs = [("field_one--words", "sextant"), (asked.0, asked.1.as_str())];
            let ((status, body), reads) =
                media_statements_of(submit(app, &url, &cookies, &html, &pairs, vec![])).await;
            assert_eq!(status, StatusCode::OK);
            searches += 1;
            assert_eq!(reads.len(), 1, "one statement a search: {reads:#?}");
            assert!(!reads[0].contains("OFFSET"), "{}", reads[0]);
            use sqlx::Row;
            let plan: Value = sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "EXPLAIN (GENERIC_PLAN, FORMAT JSON) {}",
                reads[0]
            )))
            .fetch_one(&app.db)
            .await
            .expect("explain the statement")
            .get(0);
            let mut all = Vec::new();
            nodes(&plan[0]["Plan"], &mut all);
            for node in &all {
                let kind = node["Node Type"].as_str().unwrap();
                assert!(!kind.contains("Sort") && kind != "Seq Scan", "{plan:#}");
            }
            let scans: Vec<&Value> = all
                .iter()
                .filter(|n| n["Index Name"] == "idx_item_media_type_created")
                .collect();
            assert_eq!(scans.len(), 1, "{plan:#}");
            assert_eq!(scans[0]["Node Type"], "Index Scan");

            let offered = choices(&body, "field_one");
            if let Some(found) = offered.first() {
                assert_eq!(found.text, "Media 2");
                break;
            }
            assert!(body.contains("There may be more"), "{body}");
            let older = control(&body, "field_one--older").expect("a way on");
            asked = ("field_one--older", attribute(&older, "value").unwrap());
            assert!(searches < 5, "the search goes nowhere");
            html = body;
        }
        // 12,000 rows at no more than 5,000 a search.
        assert_eq!(searches, 3);
    });
}
