// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Media field and its formatter (BG15 part 10).
//!
//! A Media field names media items of the types it allows. Its values are
//! judged on every way to write an item (the form, the JSON API, a plugin's
//! `save-item`), written to `item_reference`, and drawn with their alt text
//! from one statement for the whole page, however many Media fields and rows
//! the page has. A media item an editor unpublished shows on no page, and its
//! file is served to nobody who could not see it before.
//!
//! The tests share one site of their own, on a scratch database dropped when
//! the process exits; the stored files are removed by the test that made them.
//!
//! Requires Postgres and Redis, and the built plugins.

mod common;

use std::sync::{Arc, Mutex, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateItemType, Item, ItemType, UpdateItem};
use trovato_kernel::tap::{RequestState, UserContext};
use uuid::Uuid;

/// The page type: `field_photos` takes two images, `field_any` one media item
/// of any type.
const PAGE: &str = "bg15k_page";
/// The listed type: one image each.
const CARD: &str = "bg15k_card";

// =============================================================================
// The site
// =============================================================================

fn site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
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
    SITE.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_site()))
            .join()
            .expect("the site was not built")
    })
}

async fn build_site() -> TestApp {
    let db = common::migrated_db::migrated_scratch_db("mediafield").await;
    for plugin in ["trovato_image_styles", "trovato_media", "test_item_writer"] {
        trovato_kernel::plugin::status::install_plugin(db.pool(), plugin, "1.0.0")
            .await
            .unwrap_or_else(|e| panic!("install {plugin}: {e:#}"));
    }
    // Where the fixture plugin notes the taps it receives.
    sqlx::query(
        "CREATE TABLE tiw_log (id BIGSERIAL, tap TEXT, item_id TEXT, title TEXT, note TEXT)",
    )
    .execute(db.pool())
    .await
    .expect("the fixture plugin's table");
    let database_url = db.url();
    db.keep_until_exit().await;
    // The plugins are there: one that decides who may see fields and did not load
    // hides them all, and one that never loaded is taken for such a plugin.
    let app = TestApp::with_config(|config| {
        config.database_url = database_url;
        config.plugins_dirs = vec![common::project_root().join("plugins")];
        common::without_jit(config);
    })
    .await;
    assert!(app.state.image_styles().is_some());
    common::ensure_plugin_tables(&app, "trovato_media");
    common::ensure_translation_table(&app);
    sqlx::query(
        "INSERT INTO language (id, label, weight, is_default, direction) \
         VALUES ('it', 'Italian', 1, false, 'ltr') ON CONFLICT (id) DO NOTHING",
    )
    .execute(&app.db)
    .await
    .expect("a language to translate into");

    let photos = json!({
        "field_name": "field_photos", "label": "Photos", "field_type": "Media",
        "cardinality": 2, "settings": { "media_types": ["image"], "image_style": "w400", "translatable": true }
    });
    let any = json!({ "field_name": "field_any", "label": "Attachment", "field_type": "Media" });
    let lead = json!({
        "field_name": "field_lead", "label": "Lead", "field_type": "Media",
        "settings": { "media_types": ["image"] }
    });
    // The field the settings test saves; no other test reads it.
    let spare = json!({ "field_name": "field_spare", "label": "Spare", "field_type": "Media" });
    for (name, fields) in [(PAGE, json!([photos, any])), (CARD, json!([lead, spare]))] {
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: name.to_string(),
                label: name.to_string(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(json!({ "fields": fields })),
                kind: "content".to_string(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("create {name}: {e:#}"));
    }
    app.state.content_types().reload_from_db().await.unwrap();

    // A listing's lens shows no media field unless a site builder puts it there.
    let fields = app
        .state
        .content_types()
        .get(CARD)
        .expect("the cards")
        .fields;
    let lens = serde_json::from_value(json!({
        "fields": [{ "field": "title", "look": "title" }, { "field": "field_lead", "look": "media" }]
    }))
    .unwrap();
    trovato_kernel::display::store::save(&app.db, CARD, "summary", &lens, &fields)
        .await
        .unwrap()
        .expect("a lens with a media look");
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

/// The statements of `ran` that read a file: the media statement, and any
/// other a page would run beside it.
fn media_statements(ran: &[String]) -> Vec<&String> {
    ran.iter().filter(|s| s.contains("file_managed")).collect()
}

/// The statements of `ran` that read items, their references or their files
/// and ran more than once: what a page asks once a row. The page's total is
/// `performance_test`'s to hold, alone on its site; here another test may
/// clear a shared cache meanwhile, which costs a page one more read of
/// something else.
fn repeated_content_reads(ran: &[String]) -> Vec<&String> {
    let content = |s: &str| {
        let s = s.to_lowercase().replace('"', "");
        ["from item ", "join item ", "item_reference", "file_managed"]
            .iter()
            .any(|table| s.contains(table))
    };
    let mut seen = std::collections::HashSet::new();
    ran.iter()
        .filter(|s| content(s) && !seen.insert(s.as_str()))
        .collect()
}

// =============================================================================
// What a test makes
// =============================================================================

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A title or word of this call alone.
fn own(label: &str) -> String {
    format!("{label}{}", Uuid::now_v7().simple())
}

fn png() -> Vec<u8> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([200, 30, 30])))
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encode a PNG");
    png.into_inner()
}

const PDF: &[u8] = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

/// Upload a file of `author`: its id and its path after `/files/`. Its bytes,
/// and those of every derivative made of it, go when the test ends.
async fn upload(
    app: &TestApp,
    author: Uuid,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> (Uuid, String) {
    let up = app
        .state
        .files()
        .upload(author, name, mime, bytes)
        .await
        .unwrap_or_else(|e| panic!("upload {name}: {e:#}"));
    let path = up.uri.strip_prefix("local://").unwrap().to_string();
    let (files, id, original) = (app.state.files().clone(), up.id, path.clone());
    defer_cleanup(move || async move {
        let _ = files.delete(id).await;
        for style in files.storage().stored_styles().await.unwrap_or_default() {
            let copy = trovato_kernel::services::image_style::derivative_uri(&style, &original);
            let _ = files.storage().delete(&copy).await;
        }
    });
    (id, path)
}

/// Create an item through `ItemService`, as every form does.
async fn create(
    app: &TestApp,
    item_type: &str,
    title: &str,
    author: Uuid,
    published: bool,
    fields: Value,
) -> anyhow::Result<Uuid> {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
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
        .map(|item| item.id)
}

/// A media item of a test.
#[derive(Clone, Debug)]
struct Media {
    id: Uuid,
    name: String,
    /// Its file's path after `/files/`.
    path: String,
}

impl Media {
    /// What a page that draws it holds: the file's own name, in the address
    /// of the original and of every derivative.
    fn file_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap()
    }
}

/// An image of `author` saying `alt`, decorative without one.
async fn image(app: &TestApp, author: Uuid, published: bool, alt: Option<&str>) -> Media {
    let name = own("photo");
    let (file, path) = upload(app, author, &format!("{name}.png"), "image/png", &png()).await;
    let fields = match alt {
        Some(alt) => json!({ "file": file.to_string(), "alt": alt }),
        None => json!({ "file": file.to_string(), "decorative": true }),
    };
    let id = create(app, "image", &name, author, published, fields)
        .await
        .unwrap_or_else(|e| panic!("create an image: {e:#}"));
    Media { id, name, path }
}

async fn document(app: &TestApp) -> Media {
    let name = own("paper");
    let (file, path) = upload(
        app,
        Uuid::nil(),
        &format!("{name}.pdf"),
        "application/pdf",
        PDF,
    )
    .await;
    let fields = json!({ "file": file.to_string() });
    let id = create(app, "document", &name, Uuid::nil(), true, fields)
        .await
        .unwrap_or_else(|e| panic!("create a document: {e:#}"));
    Media { id, name, path }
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

/// Whether an item titled `title` exists.
async fn exists(app: &TestApp, title: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE title = $1)")
        .bind(title)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn stored_fields(app: &TestApp, id: Uuid) -> Value {
    sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The uses `source` has in the reference index: target and field, by field.
async fn uses_of(app: &TestApp, source: Uuid) -> Vec<(Uuid, String)> {
    sqlx::query_as(
        "SELECT target_id, field FROM item_reference WHERE source_id = $1 ORDER BY field, target_id",
    )
    .bind(source)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

// =============================================================================
// Pages and forms
// =============================================================================

async fn ask(app: &TestApp, url: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(url).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn page(app: &TestApp, url: &str, cookies: &str) -> String {
    let (status, body) = ask(app, url, cookies).await;
    assert_eq!(status, StatusCode::OK, "GET {url}: {body}");
    body
}

/// What the file route answers `cookies` for the file at `path`.
async fn file_status(app: &TestApp, path: &str, cookies: &str) -> StatusCode {
    ask(app, &format!("/files/{path}"), cookies).await.0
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

/// Every `<img>` of `html` that draws the file named `file_name`.
fn images_of<'a>(html: &'a str, file_name: &str) -> Vec<&'a str> {
    html.match_indices("<img ")
        .map(|(at, _)| &html[at..at + html[at..].find('>').unwrap()])
        .filter(|tag| tag.contains(file_name))
        .collect()
}

/// One choice of a select: its value, its words and whether it is selected.
#[derive(Debug)]
struct Choice {
    value: String,
    text: String,
    selected: bool,
}

/// The choices of the select posting `name` on `html`.
fn choices(html: &str, name: &str) -> Vec<Choice> {
    let at = html
        .find(&format!("name=\"{name}\""))
        .unwrap_or_else(|| panic!("no select {name} on the form"));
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
        .collect()
}

/// `_token` and `_form_build_id` of the item form on `html`.
fn hidden(html: &str) -> Vec<(String, String)> {
    ["_token", "_form_build_id"]
        .into_iter()
        .filter_map(|name| Some((name.to_string(), common::input_value_in(html, name)?)))
        .collect()
}

/// Post `pairs` to the form at `url`, with the hidden fields of `html`, as a
/// browser does: the answer's status, where it leads, and its body.
async fn submit(
    app: &TestApp,
    url: &str,
    cookies: &str,
    html: &str,
    pairs: &[(&str, &str)],
) -> (StatusCode, String, String) {
    let mut all = hidden(html);
    all.extend(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let body = all
        .iter()
        .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let response = app
        .request_with_cookies(
            Request::post(url)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let to = response
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, to, String::from_utf8_lossy(&bytes).into_owned())
}

/// Write `fields` to the item `id` through its JSON edit route.
async fn write_json(app: &TestApp, id: Uuid, cookies: &str, fields: Value) -> (StatusCode, String) {
    let url = format!("/item/{id}/edit");
    let form = page(app, &url, cookies).await;
    let token = common::input_value_in(&form, "_token").expect("a token");
    let response = app
        .request_with_cookies(
            Request::post(&url)
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-CSRF-Token", token)
                .body(Body::from(json!({ "fields": fields }).to_string()))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// What `save-item` answers the fixture plugin for a new page of `fields`,
/// run for `writer`.
async fn plugin_saves(app: &TestApp, title: &str, fields: Value, writer: UserContext) -> Value {
    let payload = json!({ "type": PAGE, "title": title, "fields": fields, "keep": true });
    let result = app
        .state
        .tap_dispatcher()
        .dispatch_to_plugin(
            "tap_queue_worker",
            &payload.to_string(),
            "test_item_writer",
            RequestState::new(writer, app.state.tap_services().clone()),
        )
        .await
        .expect("the fixture ran");
    serde_json::from_str(&result.output).unwrap()
}

/// `ERR_ITEM_INVALID_FIELDS`, the answer a plugin gets for a refused field.
const INVALID_FIELDS: i64 = -65;

/// Try `field_photos: value` through every way to write an item, as an
/// administrator, and check each refuses it with words holding `why`.
async fn refused_everywhere(app: &TestApp, value: &[Uuid], why: &str) {
    let ids: Vec<String> = value.iter().map(Uuid::to_string).collect();
    let (_, cookies) = common::owned_login(app, "bg15k", true).await;

    // The form.
    let title = own("bg15kform");
    let url = format!("/item/add/{PAGE}");
    let html = page(app, &url, &cookies).await;
    let mut pairs = vec![("title", title.as_str()), ("status", "1")];
    pairs.extend(ids.iter().map(|id| ("field_photos[]", id.as_str())));
    let (status, _, body) = submit(app, &url, &cookies, &html, &pairs).await;
    assert!(!exists(app, &title).await, "the form saved it: {status}");
    assert!(
        unescape(&body).contains(why),
        "the form does not say {why:?}: {status} {body}"
    );

    // The JSON API.
    let id = create(app, PAGE, &own("bg15kjson"), Uuid::nil(), true, json!({}))
        .await
        .unwrap();
    let (status, body) = write_json(app, id, &cookies, json!({ "field_photos": ids })).await;
    assert!(status.is_client_error(), "the JSON API: {status} {body}");
    assert!(body.contains(why), "the JSON API says: {body}");
    assert_eq!(stored_fields(app, id).await.get("field_photos"), None);

    // A plugin.
    let title = own("bg15kplugin");
    let out = plugin_saves(app, &title, json!({ "field_photos": ids }), admin()).await;
    assert_eq!(out["create"].as_i64(), Some(INVALID_FIELDS), "{out}");
    assert!(!exists(app, &title).await);
}

// =============================================================================
// What a write may name
// =============================================================================

#[test]
fn an_images_only_field_refuses_a_document_however_it_is_written() {
    run_test(async {
        let app = site();
        let paper = document(app).await;
        refused_everywhere(app, &[paper.id], "Photos").await;

        // The field that takes any type takes it.
        let title = own("bg15kany");
        let fields = json!({ "field_any": paper.id.to_string() });
        let id = create(app, PAGE, &title, Uuid::nil(), true, fields)
            .await
            .expect("a field of every type takes a document");
        assert_eq!(
            stored_fields(app, id).await["field_any"],
            json!(paper.id.to_string())
        );
    });
}

#[test]
fn a_field_of_two_refuses_three() {
    run_test(async {
        let app = site();
        let mut ids = Vec::new();
        for _ in 0..3 {
            ids.push(image(app, Uuid::nil(), true, Some("One of three")).await.id);
        }
        refused_everywhere(app, &ids, "Photos allows at most 2 values").await;
    });
}

#[test]
fn an_id_that_is_no_media_item_is_refused() {
    run_test(async {
        let app = site();
        let page = create(app, PAGE, &own("bg15k"), Uuid::nil(), true, json!({}))
            .await
            .unwrap();
        refused_everywhere(app, &[page], "Photos").await;
        refused_everywhere(app, &[Uuid::now_v7()], "Photos").await;
    });
}

#[test]
fn another_sites_media_is_refused() {
    run_test(async {
        let app = site();
        let theirs = image(app, Uuid::nil(), true, Some("Theirs")).await;
        let tenant = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(tenant)
            .bind(own("bg15k"))
            .execute(&app.db)
            .await
            .expect("a second site");
        let author = app.account_on(tenant, Uuid::nil()).await;
        sqlx::query("UPDATE item SET tenant_id = $2, author_id = $3 WHERE id = $1")
            .bind(theirs.id)
            .bind(tenant)
            .bind(author)
            .execute(&app.db)
            .await
            .expect("move the image to the second site");

        refused_everywhere(app, &[theirs.id], "Photos").await;
    });
}

#[test]
fn media_the_writer_may_not_view_is_refused() {
    run_test(async {
        let app = site();
        let (owner, _) = common::user_holding(app, "bg15k", &[]).await;
        let create_pages = format!("create {PAGE} content");
        let grants = ["access content", create_pages.as_str(), "edit own content"];
        let (writer, cookies) = common::user_holding(app, "bg15k", &grants).await;
        let hidden = image(app, owner, true, Some("Used nowhere")).await;
        let mine = image(app, writer, true, Some("My own")).await;

        let url = format!("/item/add/{PAGE}");
        let html = page(app, &url, &cookies).await;
        let title = own("bg15kmine");
        let pairs = |id: &str| {
            vec![
                ("title".to_string(), title.clone()),
                ("status".to_string(), "1".to_string()),
                ("field_photos[]".to_string(), id.to_string()),
            ]
        };
        let post = |html: String, id: Uuid| {
            let pairs = pairs(&id.to_string());
            let (url, cookies) = (url.clone(), cookies.clone());
            async move {
                let pairs: Vec<(&str, &str)> = pairs
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                submit(app, &url, &cookies, &html, &pairs).await
            }
        };
        let (status, _, body) = post(html, hidden.id).await;
        assert!(
            !exists(app, &title).await,
            "the form saved a page naming media its writer may not view: {status}"
        );
        assert!(unescape(&body).contains("Photos"), "{body}");
        assert!(
            !body.contains(&hidden.name),
            "the refusal gives the media item's name away"
        );

        let context =
            UserContext::authenticated(writer, grants.iter().map(|p| p.to_string()).collect());
        let out = plugin_saves(
            app,
            &own("bg15kplugin"),
            json!({ "field_photos": [hidden.id.to_string()] }),
            context,
        )
        .await;
        assert_eq!(out["create"].as_i64(), Some(INVALID_FIELDS), "{out}");

        let html = page(app, &url, &cookies).await;
        let (status, _, body) = post(html, mine.id).await;
        assert!(
            exists(app, &title).await,
            "a writer names their own media: {status} {body}"
        );
    });
}

/// Media the writer may not view is refused in the words of an id that names
/// nothing, whatever its type and whatever else is refused with it, through the
/// form and the JSON API.
#[test]
fn a_refusal_does_not_say_that_hidden_media_exists() {
    run_test(async {
        let app = site();
        let create_pages = format!("create {PAGE} content");
        let grants = ["access content", create_pages.as_str(), "edit own content"];
        let (writer, cookies) = common::user_holding(app, "bg15k", &grants).await;
        let hidden = [
            document(app).await.id,
            image(app, Uuid::nil(), true, Some("Used nowhere")).await.id,
        ];
        let page_id = create(app, PAGE, &own("bg15kjson"), writer, true, json!({}))
            .await
            .unwrap();
        let add = format!("/item/add/{PAGE}");
        let mut answers = Vec::new();
        for id in hidden.into_iter().chain([Uuid::now_v7()]) {
            // Beside an id that names nothing, each is named too.
            let ids = [Uuid::now_v7().to_string(), id.to_string()];
            let plain = |text: String| {
                let text = unescape(&text)
                    .replace(&ids[0], "NONE")
                    .replace(&ids[1], "ID");
                let said: Vec<String> = text
                    .split(['<', '>', '"', '\n'])
                    .filter(|part| part.contains("Photos: "))
                    .map(|part| part.trim().to_string())
                    .collect();
                assert!(!said.is_empty(), "no refusal: {text}");
                said
            };
            let html = page(app, &add, &cookies).await;
            let title = own("bg15kform");
            let pairs = [
                ("title", title.as_str()),
                ("status", "1"),
                ("field_photos[]", ids[0].as_str()),
                ("field_photos[]", ids[1].as_str()),
            ];
            let (_, _, form) = submit(app, &add, &cookies, &html, &pairs).await;
            let (status, json) =
                write_json(app, page_id, &cookies, json!({ "field_photos": ids })).await;
            answers.push((plain(form), status, plain(json)));
        }
        assert!(format!("{answers:?}").contains("ID"), "{answers:?}");
        assert_eq!(answers[0], answers[2], "a hidden document");
        assert_eq!(answers[1], answers[2], "a hidden image");
    });
}

/// The words of a translation name media as its item does: what the writer may
/// not view is refused as an id that names nothing, and what they may is kept.
#[test]
fn a_translation_refuses_media_its_writer_may_not_view() {
    run_test(async {
        let app = site();
        let (owner, _) = common::user_holding(app, "bg15k", &[]).await;
        let (writer, _) = common::user_holding(app, "bg15k", &["edit own content"]).await;
        let hidden = image(app, owner, true, Some("Used nowhere")).await.id;
        let mine = image(app, writer, true, Some("My own")).await.id;
        let page_id = create(app, PAGE, &own("bg15k"), writer, true, json!({}))
            .await
            .unwrap();
        let context = UserContext::authenticated(writer, vec!["edit own content".to_string()]);
        let translate = async |id: Uuid| {
            let fields = json!({ "field_photos": [id.to_string()] });
            app.state
                .items()
                .save_translation(page_id, "it", "Tradotto", &fields, &context)
                .await
                .map(|saved| saved.fields["field_photos"].clone())
                .map_err(|e| format!("{e:#}").replace(&id.to_string(), "ID"))
        };
        let missing = translate(Uuid::now_v7()).await.expect_err("no such media");
        assert!(missing.contains("Photos: ID"), "{missing}");
        assert_eq!(translate(hidden).await, Err(missing), "hidden media");
        assert_eq!(translate(mine).await, Ok(json!([mine.to_string()])));
    });
}

/// A picture that only a translation holds shows on the translated page to
/// whoever may read that page, a visitor too, and its file with it. Taken off
/// the site, the translation leaves the file as it was, and its uploader reads
/// it all along.
#[test]
fn a_picture_only_a_translation_holds_shows_to_the_readers_of_the_page() {
    run_test(async {
        let app = site();
        let (author, own_cookies) = common::user_holding(app, "bg15k", &["access content"]).await;
        let (_, admin_cookies) = common::owned_login(app, "bg15k", true).await;
        let picture = image(app, author, true, Some("Una casa")).await;
        let id = create(app, PAGE, &own("bg15k"), Uuid::nil(), true, json!({}))
            .await
            .unwrap();
        let answers = async || {
            let mut out = Vec::new();
            for cookies in ["", own_cookies.as_str(), admin_cookies.as_str()] {
                out.push(file_status(app, &picture.path, cookies).await);
            }
            out
        };
        let before = answers().await;
        assert_eq!(before[0], StatusCode::NOT_FOUND, "nothing shows it");
        assert_eq!(before[1], StatusCode::OK, "its uploader reads it");
        let fields = json!({ "field_photos": [picture.id.to_string()] });
        app.state
            .items()
            .save_translation(id, "it", "Tradotto", &fields, &admin())
            .await
            .unwrap();
        assert_eq!(answers().await, [StatusCode::OK; 3]);
        for cookies in ["", admin_cookies.as_str()] {
            let shown = page(app, &format!("/it/item/{id}"), cookies).await;
            assert!(shown.contains(picture.file_name()), "{shown}");
        }
        let original = page(app, &format!("/item/{id}"), &admin_cookies).await;
        assert!(!original.contains(picture.file_name()), "{original}");
        // Taken off the site, the translation takes nothing with it.
        app.state
            .items()
            .delete_translation(id, "it")
            .await
            .unwrap();
        assert_eq!(answers().await, before);
    });
}

/// A value is stored as the one id or as a list, as its field holds one or
/// several, whichever it was sent as.
#[test]
fn a_value_is_stored_in_its_fields_own_shape() {
    run_test(async {
        let app = site();
        let photo = image(app, Uuid::nil(), true, Some("One"))
            .await
            .id
            .to_string();
        let sent = json!({ "field_photos": photo, "field_any": [photo] });
        let stored = json!({ "field_photos": [photo], "field_any": photo });

        let made = create(app, PAGE, &own("bg15k"), Uuid::nil(), true, sent.clone())
            .await
            .unwrap();
        let edited = create(app, PAGE, &own("bg15k"), Uuid::nil(), true, json!({}))
            .await
            .unwrap();
        let (_, cookies) = common::owned_login(app, "bg15k", true).await;
        // The API takes no list for a field of one.
        let (status, body) = write_json(app, edited, &cookies, sent).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let sent = json!({ "field_photos": photo, "field_any": photo });
        let (status, body) = write_json(app, edited, &cookies, sent).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        for id in [made, edited] {
            let fields = stored_fields(app, id).await;
            for name in ["field_photos", "field_any"] {
                assert_eq!(fields[name], stored[name], "{name}: {fields}");
            }
        }
    });
}

/// A page that names media its editor may not view stays editable: a value
/// the save leaves as it was is not judged again.
#[test]
fn a_stored_choice_is_not_judged_again() {
    run_test(async {
        let app = site();
        let kept = image(app, Uuid::nil(), true, Some("Kept")).await;
        let title = own("bg15kkept");
        let id = create(
            app,
            PAGE,
            &title,
            Uuid::nil(),
            true,
            json!({ "field_photos": [kept.id.to_string()] }),
        )
        .await
        .unwrap();
        app.state.items().delete(kept.id, &admin()).await.unwrap();

        let (_, cookies) = common::owned_login(app, "bg15k", true).await;
        let (status, body) = write_json(
            app,
            id,
            &cookies,
            json!({ "field_photos": [kept.id.to_string()] }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // Beside a new choice, the old one is still not judged.
        let new = image(app, Uuid::nil(), true, Some("New")).await;
        let (status, body) = write_json(
            app,
            id,
            &cookies,
            json!({ "field_photos": [kept.id.to_string(), new.id.to_string()] }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    });
}

// =============================================================================
// Uses
// =============================================================================

#[test]
fn the_reference_index_holds_a_media_fields_uses() {
    run_test(async {
        let app = site();
        let (one, two) = (
            image(app, Uuid::nil(), true, Some("One")).await,
            image(app, Uuid::nil(), true, Some("Two")).await,
        );
        let paper = document(app).await;
        let title = own("bg15kuses");
        let id = create(
            app,
            PAGE,
            &title,
            Uuid::nil(),
            true,
            json!({
                "field_photos": [one.id.to_string(), two.id.to_string()],
                "field_any": paper.id.to_string(),
            }),
        )
        .await
        .unwrap();
        let mut photos = vec![one.id, two.id];
        photos.sort();
        let want = |photos: &[Uuid]| {
            let mut uses = vec![(paper.id, "field_any".to_string())];
            uses.extend(photos.iter().map(|id| (*id, "field_photos".to_string())));
            uses
        };
        assert_eq!(uses_of(app, id).await, want(&photos));

        app.state
            .items()
            .update(
                id,
                UpdateItem {
                    fields: Some(json!({
                        "field_photos": [two.id.to_string()],
                        "field_any": paper.id.to_string(),
                    })),
                    ..no_change()
                },
                &admin(),
            )
            .await
            .unwrap()
            .expect("the page");
        assert_eq!(uses_of(app, id).await, want(&[two.id]));
    });
}

// =============================================================================
// What a page shows
// =============================================================================

#[test]
fn a_page_shows_each_image_with_its_alt_text_and_skips_a_deleted_one() {
    run_test(async {
        let app = site();
        let described = image(app, Uuid::nil(), true, Some("A red square on a wall")).await;
        let decorative = image(app, Uuid::nil(), true, None).await;
        let paper = document(app).await;
        let title = own("bg15kshow");
        let id = create(
            app,
            PAGE,
            &title,
            Uuid::nil(),
            true,
            json!({
                "field_photos": [described.id.to_string(), decorative.id.to_string()],
                "field_any": paper.id.to_string(),
            }),
        )
        .await
        .unwrap();

        let url = format!("/item/{id}");
        let html = page(app, &url, "").await;
        for (media, alt) in [(&described, "A red square on a wall"), (&decorative, "")] {
            let images = images_of(&html, media.file_name());
            assert_eq!(images.len(), 1, "{} is drawn once: {html}", media.name);
            assert_eq!(attribute(images[0], "alt").as_deref(), Some(alt), "{html}");
            // The field's image style.
            assert!(
                images[0].contains("styles") && images[0].contains("w400"),
                "through its image style: {}",
                images[0]
            );
            assert_eq!(file_status(app, &media.path, "").await, StatusCode::OK);
        }
        // The document: a link, with the file's size.
        let link = html
            .match_indices("<a ")
            .map(|(at, _)| &html[at..at + html[at..].find("</a>").unwrap()])
            .find(|a| a.contains(paper.file_name()))
            .unwrap_or_else(|| panic!("no link to the document: {html}"));
        assert!(link.contains(&paper.name), "{link}");
        assert!(
            html.contains(&format!("{} B", PDF.len())),
            "no size: {html}"
        );

        app.state
            .items()
            .delete(described.id, &admin())
            .await
            .unwrap();
        let html = page(app, &url, "").await;
        assert!(images_of(&html, described.file_name()).is_empty(), "{html}");
        assert_eq!(images_of(&html, decorative.file_name()).len(), 1, "{html}");
        assert!(!html.contains(&described.id.to_string()), "{html}");
    });
}

/// A gather of the cards whose title holds `marker`, at `/gather/<id>`.
async fn listing(app: &TestApp, marker: &str) -> String {
    use trovato_kernel::gather::{
        DisplayFormat, FilterOperator, FilterValue, GatherQuery, QueryDefinition, QueryDisplay,
        QueryFilter,
    };
    let query_id = own("bg15k_list_");
    app.state
        .gather()
        .register_query(GatherQuery {
            query_id: query_id.clone(),
            label: "Cards".to_string(),
            description: None,
            definition: QueryDefinition {
                base_table: "item".to_string(),
                item_type: Some(CARD.to_string()),
                filters: vec![QueryFilter {
                    table_alias: None,
                    field: "title".to_string(),
                    operator: FilterOperator::Contains,
                    value: FilterValue::String(marker.to_string()),
                    exposed: false,
                    exposed_label: None,
                    widget: Default::default(),
                }],
                ..Default::default()
            },
            display: QueryDisplay {
                format: DisplayFormat::List,
                items_per_page: Some(25),
                ..Default::default()
            },
            plugin: "core".to_string(),
            created: 0,
            changed: 0,
        })
        .await
        .expect("register the listing");
    format!("/gather/{query_id}")
}

/// An item page with two Media fields, and a gather page of twenty rows with
/// one each, read all their media in one statement; so does a page of two.
#[test]
fn a_page_reads_all_its_media_in_one_statement() {
    run_test(async {
        let app = site();
        let mut media = Vec::new();
        for n in 0..20 {
            media.push(image(app, Uuid::nil(), true, Some(&format!("Alt {n} here"))).await);
        }

        let id = create(
            app,
            PAGE,
            &own("bg15kone"),
            Uuid::nil(),
            true,
            json!({
                "field_photos": [media[0].id.to_string(), media[1].id.to_string()],
                "field_any": media[2].id.to_string(),
            }),
        )
        .await
        .unwrap();
        let url = format!("/item/{id}");
        page(app, &url, "").await;
        let (html, ran) = statements_of(page(app, &url, "")).await;
        for (n, photo) in media[..3].iter().enumerate() {
            let images = images_of(&html, photo.file_name());
            assert_eq!(images.len(), 1, "photo {n}: {html}");
            assert_eq!(
                attribute(images[0], "alt"),
                Some(format!("Alt {n} here")),
                "{html}"
            );
        }
        assert_eq!(media_statements(&ran).len(), 1, "{ran:#?}");

        for rows in [2, 20] {
            let marker = own("bg15kcards");
            for (n, photo) in media[..rows].iter().enumerate() {
                create(
                    app,
                    CARD,
                    &format!("{marker} {n}"),
                    Uuid::nil(),
                    true,
                    json!({ "field_lead": photo.id.to_string() }),
                )
                .await
                .unwrap();
            }
            let url = listing(app, &marker).await;
            page(app, &url, "").await;
            let (html, ran) = statements_of(page(app, &url, "")).await;
            for (n, photo) in media[..rows].iter().enumerate() {
                let images = images_of(&html, photo.file_name());
                assert_eq!(images.len(), 1, "row {n} of {rows}: {html}");
                assert_eq!(attribute(images[0], "alt"), Some(format!("Alt {n} here")));
            }
            assert_eq!(media_statements(&ran).len(), 1, "{rows} rows: {ran:#?}");
            let repeated = repeated_content_reads(&ran);
            assert!(
                repeated.is_empty(),
                "{rows} rows: asked once a row: {repeated:#?}"
            );
        }
    });
}

// =============================================================================
// The widget
// =============================================================================

/// The form lists what is chosen and nothing else until media are asked for, so a
/// save that changes only the title keeps every choice whatever its age.
#[test]
fn an_old_choice_survives_a_save_that_changes_only_the_title() {
    run_test(async {
        let app = site();
        let chosen = image(app, Uuid::nil(), true, Some("Old and chosen")).await;
        let old = image(app, Uuid::nil(), true, Some("Old and not chosen")).await;
        let paper = document(app).await;
        let newer = image(app, Uuid::nil(), true, Some("Newer and not chosen")).await;

        let title = own("bg15kwidget");
        let id = create(
            app,
            PAGE,
            &title,
            Uuid::nil(),
            true,
            json!({ "field_photos": [chosen.id.to_string()] }),
        )
        .await
        .unwrap();
        let (_, cookies) = common::owned_login(app, "bg15k", true).await;
        let url = format!("/item/{id}/edit");
        let html = page(app, &url, &cookies).await;
        let offered = choices(&html, "field_photos[]");
        assert_eq!(offered[0].value, chosen.id.to_string(), "the choice first");
        assert!(offered[0].text.contains(&chosen.name), "{offered:?}");
        let selected: Vec<&str> = offered
            .iter()
            .filter(|c| c.selected)
            .map(|c| c.value.as_str())
            .collect();
        assert_eq!(selected, [chosen.id.to_string()]);
        assert_eq!(offered.len(), 1, "the choice alone");
        for absent in [&old, &paper, &newer] {
            assert!(!offered.iter().any(|c| c.value == absent.id.to_string()));
        }
        assert!(html.contains("Find media"), "the form offers a search");

        // What a browser sends: the title typed over, the rest as it was.
        let renamed = own("bg15krenamed");
        let mut pairs = vec![("title", renamed.as_str()), ("status", "1")];
        pairs.extend(selected.iter().map(|id| ("field_photos[]", *id)));
        let (status, _, body) = submit(app, &url, &cookies, &html, &pairs).await;
        assert!(status.is_redirection(), "{status} {body}");
        let item = Item::find_by_id(&app.db, id).await.unwrap().unwrap();
        assert_eq!(item.title, renamed);
        assert_eq!(item.fields["field_photos"], json!([chosen.id.to_string()]));
    });
}

/// A refused form shows the choices it was sent.
#[test]
fn a_refused_form_keeps_its_choices() {
    run_test(async {
        let app = site();
        let (one, two) = (
            image(app, Uuid::nil(), true, Some("One")).await,
            image(app, Uuid::nil(), true, Some("Two")).await,
        );
        let (_, cookies) = common::owned_login(app, "bg15k", true).await;
        let url = format!("/item/add/{PAGE}");
        let html = page(app, &url, &cookies).await;
        let (first, second) = (one.id.to_string(), two.id.to_string());
        let (status, _, body) = submit(
            app,
            &url,
            &cookies,
            &html,
            &[
                ("title", ""),
                ("field_photos[]", &first),
                ("field_photos[]", &second),
            ],
        )
        .await;
        assert!(!status.is_redirection(), "no title: {status}");
        let kept: Vec<String> = choices(&body, "field_photos[]")
            .into_iter()
            .filter(|c| c.selected)
            .map(|c| c.value)
            .collect();
        assert_eq!(kept, [first, second]);
    });
}

// =============================================================================
// Hidden media
// =============================================================================

/// A picture an editor unpublished shows on no page and its file is served to
/// no visitor; the form says so before the save, the save warns and is not
/// refused, and publishing the picture shows it.
#[test]
fn an_unpublished_picture_stays_hidden_until_it_is_published() {
    run_test(async {
        let app = site();
        let shown = image(app, Uuid::nil(), true, Some("Shown")).await;
        let hidden = image(app, Uuid::nil(), false, Some("Hidden for now")).await;
        let title = own("bg15khidden");
        let id = create(
            app,
            PAGE,
            &title,
            Uuid::nil(),
            true,
            json!({ "field_photos": [shown.id.to_string(), hidden.id.to_string()] }),
        )
        .await
        .expect("a page may name an unpublished picture");
        let url = format!("/item/{id}");

        // The page and the file route give the same answer.
        let html = page(app, &url, "").await;
        assert_eq!(images_of(&html, shown.file_name()).len(), 1, "{html}");
        assert!(!html.contains(hidden.file_name()), "{html}");
        assert!(!html.contains("Hidden for now"), "{html}");
        assert_eq!(file_status(app, &shown.path, "").await, StatusCode::OK);
        assert_eq!(
            file_status(app, &hidden.path, "").await,
            StatusCode::NOT_FOUND
        );

        // The form marks it.
        let (_, cookies) = common::owned_login(app, "bg15k", true).await;
        let edit = format!("/item/{id}/edit");
        let form = page(app, &edit, &cookies).await;
        let offered = choices(&form, "field_photos[]");
        let words = |media: &Media| {
            offered
                .iter()
                .find(|c| c.value == media.id.to_string())
                .unwrap_or_else(|| panic!("{} is not offered", media.name))
                .text
                .clone()
        };
        assert!(words(&hidden).contains("not shown to visitors"));
        assert!(!words(&shown).contains("not shown to visitors"));

        // The save warns, naming it.
        let (first, second) = (shown.id.to_string(), hidden.id.to_string());
        let (status, to, body) = submit(
            app,
            &edit,
            &cookies,
            &form,
            &[
                ("title", title.as_str()),
                ("status", "1"),
                ("field_photos[]", &first),
                ("field_photos[]", &second),
            ],
        )
        .await;
        assert!(status.is_redirection(), "never a refusal: {status} {body}");
        let landed = page(app, &to, &cookies).await;
        let warning = landed
            .find("not shown to visitors")
            .unwrap_or_else(|| panic!("no warning after the save: {landed}"));
        let around = &landed[warning.saturating_sub(400)..(warning + 400).min(landed.len())];
        assert!(around.contains(&hidden.name), "names it: {around}");
        assert!(!around.contains(&shown.name), "and only it: {around}");

        // Published, it shows, on the page and at its address.
        app.state
            .items()
            .update(
                hidden.id,
                UpdateItem {
                    status: Some(1),
                    ..no_change()
                },
                &admin(),
            )
            .await
            .unwrap()
            .expect("the picture");
        let html = page(app, &url, "").await;
        let images = images_of(&html, hidden.file_name());
        assert_eq!(images.len(), 1, "{html}");
        assert_eq!(
            attribute(images[0], "alt").as_deref(),
            Some("Hidden for now")
        );
        assert_eq!(file_status(app, &hidden.path, "").await, StatusCode::OK);
    });
}

/// A page showing the media item `media` in the field of every type.
async fn page_showing(app: &TestApp, media: Uuid) -> String {
    let fields = json!({ "field_any": media.to_string() });
    let id = create(app, PAGE, &own("bg15kshows"), Uuid::nil(), true, fields)
        .await
        .unwrap();
    format!("/item/{id}")
}

/// Who administers files is served every file, and so sees an unpublished
/// picture; a remote video has no file, and only who sees every media item, or
/// its author, sees one that is not published.
#[test]
fn administering_files_does_not_show_an_unpublished_remote_video() {
    run_test(async {
        let app = site();
        let far = own("far");
        let address = format!("https://video.example.com/{far}");
        let fields = json!({ "url": { "uri": address } });
        let remote = create(app, "remote_video", &far, Uuid::nil(), false, fields)
            .await
            .unwrap();
        let video = page_showing(app, remote).await;
        let photo = image(app, Uuid::nil(), false, Some("Not yet")).await;
        let picture = page_showing(app, photo.id).await;
        for (grant, sees_video) in [
            ("access files", false),
            ("administer files", false),
            ("access media overview", true),
        ] {
            let grants = ["access content", grant];
            let (_, cookies) = common::user_holding(app, "bg15k", &grants).await;
            let html = page(app, &video, &cookies).await;
            assert_eq!(html.contains(&address), sees_video, "{grant}: {html}");
            assert_eq!(html.contains(&far), sees_video, "{grant}: {html}");
            let html = page(app, &picture, &cookies).await;
            assert!(html.contains(photo.file_name()), "{grant}: {html}");
        }
    });
}

/// What a media type limits the sight of, a page showing its media items does
/// not give away: not a remote video's address, not a picture's words.
#[test]
fn a_media_items_own_field_limits_hold_on_the_page() {
    run_test(async {
        let app = site();
        let limited = json!({ "access": { "view": true } });
        let clip = own("bg15kclip")[..24].to_string();
        let shot = own("bg15kshot")[..24].to_string();
        for (name, source, source_field, fields) in [
            (
                &clip,
                "oembed",
                "url",
                json!([{ "field_name": "url", "label": "Address", "field_type": "Link",
                         "settings": limited }]),
            ),
            (
                &shot,
                "image",
                "file",
                json!([{ "field_name": "file", "label": "File", "field_type": "File" },
                       { "field_name": "alt", "label": "Alt",
                         "field_type": { "Text": { "max_length": null } }, "settings": limited }]),
            ),
        ] {
            ItemType::create(
                &app.db,
                CreateItemType {
                    type_name: name.clone(),
                    label: name.clone(),
                    description: None,
                    has_title: Some(true),
                    title_label: None,
                    plugin: "core".to_string(),
                    settings: Some(json!({
                        "fields": fields,
                        "media": { "source": source, "source_field": source_field }
                    })),
                    kind: "media".to_string(),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("create {name}: {e:#}"));
        }
        app.state.content_types().reload_from_db().await.unwrap();

        let far = own("far");
        let address = format!("https://video.example.com/{far}");
        let fields = json!({ "url": { "uri": address } });
        let video = create(app, &clip, &far, Uuid::nil(), true, fields)
            .await
            .unwrap();
        let (file, path) = upload(app, Uuid::nil(), "shot.png", "image/png", &png()).await;
        let words = own("words");
        let fields = json!({ "file": file.to_string(), "alt": words });
        let photo = create(app, &shot, &own("shot"), Uuid::nil(), true, fields)
            .await
            .unwrap();
        let file_name = path.rsplit('/').next().unwrap();

        let may = [
            "access content",
            &format!("view field {clip} url"),
            &format!("view field {shot} alt"),
        ]
        .map(str::to_string);
        let may: Vec<&str> = may.iter().map(String::as_str).collect();
        let (_, cookies) = common::user_holding(app, "bg15k", &may).await;
        let (video, photo) = (
            page_showing(app, video).await,
            page_showing(app, photo).await,
        );
        for (cookies, sees) in [("", false), (cookies.as_str(), true)] {
            let html = page(app, &video, cookies).await;
            assert_eq!(html.contains(&address), sees, "{html}");
            let html = page(app, &photo, cookies).await;
            assert_eq!(images_of(&html, file_name).len(), 1, "{html}");
            assert_eq!(html.contains(&words), sees, "{html}");
        }
    });
}

/// A media item shows the file its source names now, however the id is written,
/// and none it held before; a reader of a stage gets that stage's file and
/// words, and everyone else Live's.
#[test]
fn a_replaced_source_shows_its_own_file_and_words() {
    run_test(async {
        let app = site();
        let photo = image(app, Uuid::nil(), true, Some("The first")).await;
        let title = own("bg15kreplaced");
        let fields = json!({ "field_photos": [photo.id.to_string()] });
        let id = create(app, PAGE, &title, Uuid::nil(), true, fields.clone())
            .await
            .unwrap();
        let name = |path: &str| path.rsplit('/').next().unwrap().to_string();
        let url = format!("/item/{id}");
        let stage = common::create_test_stage(app, "bg15k").await;
        let grants = ["access content", "use stages"];
        let (_, reader) = common::user_holding(app, "bg15k", &grants).await;

        // Replaced on Live: the first file is still there, and still the
        // media item's.
        let (second, path) = upload(app, Uuid::nil(), "second.png", "image/png", &png()).await;
        let second_name = name(&path);
        app.state
            .items()
            .update(
                photo.id,
                UpdateItem {
                    fields: Some(json!({ "file": second.to_string(), "alt": "The second" })),
                    ..no_change()
                },
                &admin(),
            )
            .await
            .unwrap()
            .expect("the picture");
        sqlx::query("UPDATE file_managed SET media_id = $1 WHERE uri = $2 OR id = $3")
            .bind(photo.id)
            .bind(format!("local://{}", photo.path))
            .bind(second)
            .execute(&app.db)
            .await
            .unwrap();

        // Replaced again in the stage, where the page names it too.
        let (third, path) = upload(app, Uuid::nil(), "third.png", "image/png", &png()).await;
        let third_name = name(&path);
        sqlx::query("UPDATE file_managed SET media_id = $1, media_stage_id = $2 WHERE id = $3")
            .bind(photo.id)
            .bind(stage)
            .bind(third)
            .execute(&app.db)
            .await
            .unwrap();
        // No save puts a media item in a stage yet; the reader is ready for one.
        sqlx::query(
            "WITH r AS (INSERT INTO item_revision \
                 (id, item_id, author_id, title, status, fields, created, stage_id) \
               SELECT gen_random_uuid(), id, author_id, title, 1, $2, created, $3 \
               FROM item WHERE id = $1 RETURNING id, item_id) \
             INSERT INTO stage_item_revision (stage_id, item_id, revision_id, staged_at) \
             SELECT $3, item_id, id, 1 FROM r",
        )
        .bind(photo.id)
        .bind(json!({ "file": third.to_string(), "alt": "The third" }))
        .bind(stage)
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .items()
            .update_in_stage(
                id,
                UpdateItem {
                    fields: Some(fields),
                    log: Some("In the stage".to_string()),
                    ..no_change()
                },
                stage,
                &admin(),
            )
            .await
            .expect("save in the stage")
            .expect("the page");

        let shows = |url: String, cookies: String, want: (String, &'static str)| {
            let first = photo.file_name().to_string();
            let files = [first, second_name.clone(), third_name.clone()];
            async move {
                let html = page(app, &url, &cookies).await;
                for file in files {
                    let images = images_of(&html, &file);
                    assert_eq!(images.len(), usize::from(file == want.0), "{file}: {html}");
                    for image in images {
                        assert_eq!(attribute(image, "alt").as_deref(), Some(want.1));
                    }
                }
            }
        };
        let live = (second_name.clone(), "The second");
        shows(url.clone(), String::new(), live.clone()).await;
        shows(url.clone(), reader.clone(), live.clone()).await;
        let staged = format!("{url}?stage={stage}");
        shows(staged.clone(), String::new(), live.clone()).await;
        shows(staged, reader, (third_name.clone(), "The third")).await;

        // An id as an import may have written it.
        for written in [
            second.simple().to_string(),
            format!(" {second}\n"),
            second.urn().to_string(),
        ] {
            sqlx::query(
                "UPDATE item SET fields = jsonb_set(fields, '{file}', to_jsonb($2::text)) \
                 WHERE id = $1",
            )
            .bind(photo.id)
            .bind(&written)
            .execute(&app.db)
            .await
            .unwrap();
            shows(url.clone(), String::new(), live.clone()).await;
        }
    });
}

// =============================================================================
// Stages, players and the field's settings
// =============================================================================

/// A page whose version in a stage names a picture that waits on the stage shows
/// it to a reader of that stage and to nobody else. One that names a picture on
/// Live does not, as its file is not served for that use. Each time the file
/// route says the same.
#[test]
fn a_stages_choice_shows_in_that_stage_alone() {
    run_test(async {
        let app = site();
        let stage = common::create_test_stage(app, "bg15k").await;
        let grants = ["access content", "use stages"];
        let (_, reader) = common::user_holding(app, "bg15k", &grants).await;
        for waits in [true, false] {
            let photo = image(app, Uuid::nil(), true, Some("Only in the stage")).await;
            if waits {
                sqlx::query("UPDATE file_managed SET media_stage_id = $2 WHERE media_id = $1")
                    .bind(photo.id)
                    .bind(stage)
                    .execute(&app.db)
                    .await
                    .unwrap();
            }
            let title = own("bg15kstage");
            let id = create(app, PAGE, &title, Uuid::nil(), true, json!({}))
                .await
                .unwrap();
            let fields = json!({ "field_photos": [photo.id.to_string()] });
            app.state
                .items()
                .update_in_stage(
                    id,
                    UpdateItem {
                        fields: Some(fields),
                        ..no_change()
                    },
                    stage,
                    &admin(),
                )
                .await
                .expect("save in the stage")
                .expect("the page");

            let staged = format!("/item/{id}?stage={stage}");
            for (url, cookies, shown) in [
                (format!("/item/{id}"), "", false),
                (staged.clone(), "", false),
                (staged, reader.as_str(), waits),
            ] {
                let html = page(app, &url, cookies).await;
                let images = images_of(&html, photo.file_name());
                assert_eq!(
                    images.len(),
                    usize::from(shown),
                    "{url} as {cookies:?}: {html}"
                );
                let served = file_status(app, &photo.path, cookies).await;
                assert_eq!(served == StatusCode::OK, shown, "the file: {served}");
            }
        }
    });
}

/// An audio file plays with a link to its transcript, which is on the page
/// through its own text format; a remote video is a link to its address.
#[test]
fn audio_has_its_transcript_and_a_remote_video_is_a_link() {
    run_test(async {
        let app = site();
        let name = own("talk");
        let (file, path) = upload(
            app,
            Uuid::nil(),
            &format!("{name}.txt"),
            "text/plain",
            b"stands in for sound",
        )
        .await;
        // No upload takes a sound file yet; one can be there from an import.
        sqlx::query("UPDATE file_managed SET filemime = 'audio/mpeg' WHERE id = $1")
            .bind(file)
            .execute(&app.db)
            .await
            .unwrap();
        let audio = create(
            app,
            "audio",
            &name,
            Uuid::nil(),
            true,
            json!({
                "file": file.to_string(),
                "transcript": { "value": "Good <evening>", "format": "plain_text" },
            }),
        )
        .await
        .unwrap();
        let far = own("far");
        let address = format!("https://video.example.com/{far}");
        let remote = create(
            app,
            "remote_video",
            &far,
            Uuid::nil(),
            true,
            json!({ "url": { "uri": address } }),
        )
        .await
        .unwrap();
        for (media, holds) in [
            (
                audio,
                vec![
                    format!("<audio src=\"/files/{path}\" controls"),
                    format!(">Transcript of {name}</a>"),
                    "Good &lt;evening&gt;".to_string(),
                ],
            ),
            (remote, vec![format!("<a href=\"{address}\">{far}</a>")]),
        ] {
            let id = create(
                app,
                PAGE,
                &own("bg15kplays"),
                Uuid::nil(),
                true,
                json!({ "field_any": media.to_string() }),
            )
            .await
            .unwrap();
            let html = unescape(&page(app, &format!("/item/{id}"), "").await);
            for part in holds {
                assert!(html.contains(&part), "no {part}: {html}");
            }
        }
    });
}

/// The form that adds a field offers Media and not File; the field's own form
/// saves its media types and image style, and takes none it does not offer.
#[test]
fn the_field_form_saves_the_types_and_the_style() {
    run_test(async {
        let app = site();
        let (_, cookies) = common::owned_login(app, "bg15k", true).await;
        let fields = format!("/admin/structure/types/{CARD}/fields");
        let html = page(app, &fields, &cookies).await;
        assert!(html.contains("<option value=\"media\""), "{html}");
        assert!(!html.contains("<option value=\"file\""), "{html}");

        let url = format!("{fields}/field_spare/edit");
        let settings = || {
            app.state
                .content_types()
                .get(CARD)
                .expect("the cards")
                .fields
                .into_iter()
                .find(|f| f.field_name == "field_spare")
                .expect("the field")
                .settings
        };
        let save = |types: &'static [&'static str], style: &'static str| {
            let (url, cookies) = (url.clone(), cookies.clone());
            async move {
                let form = page(app, &url, &cookies).await;
                let mut pairs = vec![
                    ("label", "Spare"),
                    ("cardinality", "1"),
                    ("image_style", style),
                ];
                pairs.extend(types.iter().map(|t| ("media_types[]", *t)));
                submit(app, &url, &cookies, &form, &pairs).await
            }
        };
        let (status, _, body) = save(&["image", "video"], "w400").await;
        assert!(status.is_redirection(), "{status} {body}");
        let kept = settings();
        assert_eq!(kept["media_types"], json!(["image", "video"]));
        assert_eq!(kept["image_style"], "w400");
        let form = page(app, &url, &cookies).await;
        let style = choices(&form, "image_style");
        assert!(
            style.iter().any(|c| c.value == "w400" && c.selected),
            "{style:?}"
        );

        // A type that is no media type, and a style the site does not have.
        for (types, style) in [(&[PAGE][..], ""), (&[][..], "no_such_style")] {
            let (status, _, body) = save(types, style).await;
            assert!(!status.is_redirection(), "{status}");
            assert!(unescape(&body).contains("from the list"), "{body}");
            assert_eq!(settings(), kept);
        }

        // None checked and no style: every type, and no setting left.
        let (status, _, body) = save(&[], "").await;
        assert!(status.is_redirection(), "{status} {body}");
        assert!(settings().get("media_types").is_none_or(Value::is_null));
        assert!(settings().get("image_style").is_none_or(Value::is_null));
    });
}

// =============================================================================
// On a tag
// =============================================================================

/// A Media field a site adds to its tag type is on the tag form with the
/// media its editor may choose, as on an item form, and the choice is saved
/// on the tag item.
#[test]
fn a_tag_form_offers_the_media_of_a_media_field_and_saves_the_choice() {
    run_test(async {
        let app = site();
        app.ensure_plugin_enabled("trovato_categories").await;
        let picture = image(app, Uuid::nil(), true, Some("Cover")).await;
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = &sfx[sfx.len() - 10..];
        let (tag_type, category) = (format!("bg15kt_{sfx}"), format!("bg15kc_{sfx}"));
        {
            let (db, tag_type, category) = (app.db.clone(), tag_type.clone(), category.clone());
            defer_cleanup(move || async move {
                for (sql, key) in [
                    ("DELETE FROM item WHERE category_id = $1", &category),
                    ("DELETE FROM category WHERE id = $1", &category),
                    ("DELETE FROM item_type WHERE type = $1", &tag_type),
                ] {
                    let _ = sqlx::query(sql).bind(key).execute(&db).await;
                }
            });
        }
        let settings = json!({
            "has_page": false,
            "fields": [
                {"field_name": "description", "field_type": "TextLong", "label": "Description"},
                {"field_name": "weight", "field_type": "Integer", "label": "Weight"},
                {"field_name": "slug", "field_type": {"Text": {"max_length": 128}}, "label": "Slug"},
                {"field_name": "parent", "field_type": {"RecordReference": tag_type.clone()},
                 "label": "Parents", "cardinality": -1, "settings": {"system": true}},
                {"field_name": "field_cover", "field_type": "Media", "label": "Cover",
                 "required": true, "settings": {"media_types": ["image"]}}
            ]
        });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, \
             settings, kind) VALUES ($1, 'Covered tag', '', TRUE, 'Name', 'core', $2, 'tag')",
        )
        .bind(&tag_type)
        .bind(&settings)
        .execute(&app.db)
        .await
        .expect("a tag type with a Media field");
        app.state.content_types().reload_from_db().await.unwrap();
        app.state
            .categories()
            .create_category(trovato_kernel::models::CreateCategory {
                id: category.clone(),
                label: "Covered".to_string(),
                description: None,
                hierarchy: Some(0),
                weight: None,
            })
            .await
            .expect("a category");
        sqlx::query("UPDATE category SET tag_type = $2 WHERE id = $1")
            .bind(&category)
            .bind(&tag_type)
            .execute(&app.db)
            .await
            .expect("the category's tag type");

        let (_, cookies) = common::owned_login(app, "bg15kt", true).await;
        let url = format!("/admin/structure/categories/{category}/tags/add");
        let html = page(app, &url, &cookies).await;
        let form = common::form_in(&html, "category_tag_form").expect("the tag form");
        assert!(
            !form.contains(r#"type="file""#),
            "the tag form is not sent in parts, so it offers no upload: {form}"
        );
        let label = own("Covered");
        let id = picture.id.to_string();
        // "Find media" shows the form again with what it found, saving nothing.
        let (status, _, found) = submit(
            app,
            &url,
            &cookies,
            &html,
            &[
                ("label", label.as_str()),
                ("weight", "0"),
                ("field_cover--words", &picture.name),
                ("field_cover--find", ""),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert!(!exists(app, &label).await, "a search saves nothing");
        assert!(
            choices(&found, "field_cover").iter().any(|c| c.value == id),
            "the picture is offered: {found}"
        );
        let (status, _, body) = submit(
            app,
            &url,
            &cookies,
            &found,
            &[
                ("label", label.as_str()),
                ("weight", "0"),
                ("field_cover", &id),
            ],
        )
        .await;
        assert!(status.is_redirection(), "{status} {body}");
        let tag: Uuid = sqlx::query_scalar(
            "SELECT id FROM item WHERE category_id = $1 AND title = $2 AND kind = 2",
        )
        .bind(&category)
        .bind(&label)
        .fetch_one(&app.db)
        .await
        .expect("the tag item");
        let fields = stored_fields(app, tag).await;
        assert!(
            fields["field_cover"].to_string().contains(&id),
            "the choice is saved: {fields}"
        );
    });
}
