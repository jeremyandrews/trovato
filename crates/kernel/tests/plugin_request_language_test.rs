#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A plugin can tell which language the page it serves or decorates is rendered
//! in (B525, BL-97): `ApiRequest::language` on its routes, the
//! `request-context` `language` host call in any tap, and a `tap_item_view`
//! that receives the item in the reader's language.
//!
//! Drives the real `plugins/test_plugin_api` wasm over HTTP, on a database of
//! this process's own whose languages are English (the default, unprefixed) and
//! Italian, and no other. Nothing else sees that database and it is dropped
//! when the process exits, so the tests remove nothing themselves.
//!
//! Requires Postgres + Redis and the plugins' `.wasm`
//! (`./scripts/ci-build-plugins.sh`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test};
use serde_json::{Value, json};
use tower_sessions::session_store::SessionStore;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateUrlAlias, SiteConfig, UrlAlias};
use trovato_kernel::tap::{DispatchOutcome, RequestServices, RequestState, UserContext};
use uuid::Uuid;

const PLUGIN: &str = "test_plugin_api";
/// Hides `field_secret` from a viewer without [`SEE_SECRET`].
const FIELD_ACCESS: &str = "trovato_field_access_ref";
const SEE_SECRET: &str = "view b525 secrets";
/// A plugin that never reads the language.
const UNAWARE: &str = "test_route_share_a";
/// Finds the other posts of a series by a field it is given.
const SERIES: &str = "trovato_series";
/// The type `test_plugin_api`'s view tap answers for.
const ITEM_TYPE: &str = "test_request_language";

fn app() -> &'static TestApp {
    static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build()))
            .join()
            .expect("app init thread panicked")
    })
}

async fn build() -> TestApp {
    let db = common::migrated_db::migrated_scratch_db("b525_language").await;
    for plugin in [PLUGIN, FIELD_ACCESS, UNAWARE, SERIES] {
        trovato_kernel::plugin::status::install_plugin(db.pool(), plugin, "1.0.0")
            .await
            .expect("install a plugin");
    }
    let settings = json!({ "fields": [
        { "field_name": "field_summary", "field_type": "TextLong", "label": "Summary" },
        { "field_name": "field_secret", "field_type": "TextLong", "label": "Secret" },
    ]});
    sqlx::query(
        "INSERT INTO item_type (type, label, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Request language', true, 'Title', 'core', $2)",
    )
    .bind(ITEM_TYPE)
    .bind(settings)
    .execute(db.pool())
    .await
    .expect("seed the item type");
    SiteConfig::set(
        db.pool(),
        &format!("plugin.{FIELD_ACCESS}.field_rules"),
        json!({ "role_rules": { ITEM_TYPE: { "field_secret": SEE_SECRET } } }),
    )
    .await
    .expect("set the field rules");

    let url = db.url();
    let app = TestApp::with_config(|config| {
        config.database_url = url;
        config.plugins_dirs = vec![common::project_root().join("plugins")];
    })
    .await;
    // The harness gives every app more languages than the two of this file.
    sqlx::query("DELETE FROM language WHERE id NOT IN ('en', 'it')")
        .execute(&app.db)
        .await
        .expect("keep two languages");
    app.state.reload_languages().await.expect("reload");
    db.drop_at_exit();
    app
}

/// GET `path` with `headers`: the status and the body.
async fn get(path: &str, headers: &[(&str, &str)]) -> (StatusCode, String) {
    let mut request = Request::get(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    answer(
        app()
            .request(request.body(Body::empty()).expect("a request"))
            .await,
    )
    .await
}

async fn answer(response: axum::response::Response) -> (StatusCode, String) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read the body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The JSON a fixture printed inside the element that starts with `tag`.
fn told(html: &str, tag: &str) -> Value {
    let at = html
        .find(tag)
        .unwrap_or_else(|| panic!("no {tag} in:\n{html}"));
    let text = &html[at + tag.len()..];
    let text = text[..text.find('<').expect("the element ends")]
        .replace("&quot;", "\"")
        .replace("&#x2F;", "/")
        .replace("&amp;", "&");
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

/// What the plugin is told both ways on a page in `language`.
fn expected(language: &str, prefix: &str) -> Value {
    json!({
        "request": language,
        "host": {
            "language": language, "prefix": prefix,
            "default": "en", "languages": ["en", "it"],
        },
    })
}

/// A visitor's cookies, their session choosing Italian.
async fn session_in_italian() -> String {
    let response = app()
        .request(
            Request::get("/tpa/form")
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    let cookies = common::extract_cookies(&response);
    let id = cookies
        .split("; ")
        .find_map(|c| c.strip_prefix("id="))
        .expect("the form opens a session")
        .parse()
        .expect("a session id");
    let pool = trovato_kernel::session::create_session_pool(&trovato_test_utils::env::redis_url())
        .await
        .expect("open the session store");
    let store = tower_sessions_redis_store::RedisStore::new(pool);
    let mut record = store
        .load(&id)
        .await
        .expect("read the session")
        .expect("the session is there");
    record.data.insert(
        trovato_kernel::middleware::language::SESSION_ACTIVE_LANGUAGE.to_string(),
        json!("it"),
    );
    store.save(&record).await.expect("write the session");
    cookies
}

/// A published item in English with an Italian translation, which alone holds
/// `field_secret`, both at the returned address.
async fn translated_item() -> (Uuid, String) {
    translated(
        ITEM_TYPE,
        json!({ "field_summary": "In October" }),
        json!({ "field_summary": "In ottobre", "field_secret": "tra i filari" }),
    )
    .await
}

/// A published `item_type` item, "The harvest", with an Italian translation,
/// "La vendemmia", both at the returned address.
async fn translated(item_type: &str, fields: Value, italian: Value) -> (Uuid, String) {
    let app = app();
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: "The harvest".to_string(),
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
        .expect("create an item")
        .id;
    common::translate(&app.db, id, "it", "La vendemmia", italian).await;
    let alias = format!("/b525-{}", id.simple());
    for language in ["en", "it"] {
        UrlAlias::create(
            &app.db,
            CreateUrlAlias {
                source: format!("/item/{id}"),
                alias: alias.clone(),
                language: Some(language.to_string()),
                stage_id: Some(LIVE_STAGE_ID),
            },
        )
        .await
        .expect("create an alias");
    }
    (id, alias)
}

#[test]
fn a_route_is_told_the_negotiated_language_both_ways() {
    run_test(async {
        let session = session_in_italian().await;
        let italian = expected("it", "/it");
        for (path, headers, wanted) in [
            ("/it/tpa/language", vec![], &italian),
            ("/tpa/language", vec![], &expected("en", "")),
            ("/tpa/language", vec![("accept-language", "it")], &italian),
            // The session's choice wins over the browser's.
            (
                "/tpa/language",
                vec![("cookie", session.as_str()), ("accept-language", "en")],
                &italian,
            ),
            // A language the site does not have is not one a page is in.
            (
                "/tpa/language",
                vec![("accept-language", "fr")],
                &expected("en", ""),
            ),
        ] {
            let (status, body) = get(path, &headers).await;
            assert_eq!(status, StatusCode::OK, "{path} {headers:?}: {body}");
            let body: Value = serde_json::from_str(&body).expect("JSON");
            assert_eq!(&body, wanted, "{path} {headers:?}");
        }
    });
}

/// A failed form is shown on its page again, which the plugin is asked for a
/// second time.
#[test]
fn a_page_asked_for_again_by_a_failed_form_is_told_the_language() {
    run_test(async {
        let path = "/it/tpa/language?form=1";
        let response = app()
            .request(Request::get(path).body(Body::empty()).expect("a request"))
            .await;
        let cookies = common::extract_cookies(&response);
        let (_, page) = answer(response).await;
        let wanted = expected("it", "/it");
        assert_eq!(told(&page, "<p id=\"tpa-language\">"), wanted);

        let body = common::form_fields(&page, "test_plugin_api_language") + "&message=";
        let (status, again) = answer(
            app()
                .request_with_cookies(
                    Request::post("/it/tpa/language")
                        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                        .body(Body::from(body))
                        .expect("a request"),
                    &cookies,
                )
                .await,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{again}");
        assert_eq!(told(&again, "<p id=\"tpa-language\">"), wanted);
    });
}

/// Outside a request, and from a service that has no item service to ask (a
/// mail or geocoding slot, the cache purge).
#[test]
fn a_tap_outside_a_request_is_told_the_default_language() {
    run_test(async {
        let app = app();
        let input = json!({
            "name": "b525", "payload": null, "run_at": 0, "fired_at": 0, "attempt": 1,
        })
        .to_string();
        let timer = app
            .state
            .cron()
            .dispatch_background_tap("tap_timer", PLUGIN, &input)
            .await
            .expect("the app has a dispatcher");
        let bare =
            RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
                .with_plugin_runtime(app.state.plugin_runtime().clone());
        let slot = app
            .state
            .tap_dispatcher()
            .dispatch_to_plugin_outcome(
                "tap_timer",
                &input,
                PLUGIN,
                RequestState::new(UserContext::anonymous(), bare),
            )
            .await;
        for outcome in [timer, slot] {
            let DispatchOutcome::Ok(result) = outcome else {
                panic!("the tap failed: {outcome:?}");
            };
            let heard: Value = serde_json::from_str(&result.output).expect("JSON");
            assert_eq!(heard, expected("en", "")["host"]);
        }
    });
}

/// The view tap gets the item its reader sees. A field that reader may not see
/// is not in it, though the translation alone holds it: one who may see it
/// shows that it does.
#[test]
fn a_view_tap_receives_the_item_the_reader_sees() {
    run_test(async {
        let (_, alias) = translated_item().await;
        let (_, trusted) =
            common::user_holding(app(), "b525", &["access content", SEE_SECRET]).await;
        let italian = format!("/it{alias}");
        for (path, cookies, wanted) in [
            (
                &italian,
                "",
                json!({
                    "title": "La vendemmia", "language": "it",
                    "fields": { "field_summary": "In ottobre" },
                }),
            ),
            (
                &italian,
                trusted.as_str(),
                json!({
                    "title": "La vendemmia", "language": "it",
                    "fields": { "field_summary": "In ottobre", "field_secret": "tra i filari" },
                }),
            ),
            (
                &alias,
                "",
                json!({
                    "title": "The harvest", "language": "en",
                    "fields": { "field_summary": "In October" },
                }),
            ),
        ] {
            let (status, page) = get(path, &[("cookie", cookies)]).await;
            assert_eq!(status, StatusCode::OK, "{path}: {page}");
            assert_eq!(told(&page, "<p class=\"tpa-view\">"), wanted, "{path}");
            assert_eq!(
                page.contains("tra i filari"),
                !cookies.is_empty(),
                "{path}: the secret is on the page of whoever may see it alone"
            );
        }
    });
}

/// A plugin that finds items by a field it is given still finds them on a
/// translated page, where that field is in the reader's language.
#[test]
fn a_translated_series_is_still_a_series() {
    run_test(async {
        let mut alias = String::new();
        for _ in 0..2 {
            (_, alias) = translated(
                "blog",
                json!({ "field_series_title": "Wine", "field_body": "B525" }),
                json!({ "field_series_title": "Vino", "field_body": "B525" }),
            )
            .await;
        }
        for (path, name) in [(format!("/it{alias}"), "Vino"), (alias, "Wine")] {
            let (status, page) = get(&path, &[]).await;
            assert_eq!(status, StatusCode::OK, "{path}: {page}");
            let heading = format!("<strong class=\"series-nav__title\">{name}</strong>");
            assert!(page.contains("Part 2 of 2 in the series"), "{path}: {page}");
            assert!(page.contains(&heading), "{path}: {page}");
        }
    });
}

/// What an editor or a tool reads to change stays the stored item in every
/// language: written back translated, it would replace the original's words.
#[test]
fn an_item_read_to_be_changed_is_the_stored_one() {
    run_test(async {
        let (id, _) = translated_item().await;
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
        let items = app().state.items();
        trovato_kernel::i18n::scope_request(async {
            trovato_kernel::i18n::set_request_language("it", "/it");
            let (viewed, _) = items
                .load_for_view(id, &admin)
                .await
                .expect("view")
                .expect("the item");
            assert_eq!(viewed.title, "La vendemmia");
            for operation in ["view", "edit", "delete"] {
                let read = items
                    .load_for_view_filtered(id, &admin, operation)
                    .await
                    .expect("read")
                    .expect("the item");
                assert_eq!(read.title, "The harvest", "{operation}");
            }
        })
        .await;
    });
}

#[test]
fn a_plugin_that_never_reads_the_language_answers_as_before() {
    run_test(async {
        for path in ["/probe/7", "/it/probe/7"] {
            let (status, body) = get(path, &[]).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(
                body, r#"{"callback":"probe","params":{"id":"7"},"plugin":"test_route_share_a"}"#,
                "{path}"
            );
        }
    });
}
