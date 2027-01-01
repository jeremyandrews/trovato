#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A per content type "has its own page" setting (B306): unchecked, an item
//! of that type answers 404 at its own address (to an administrator, its
//! page with a warning), is left out of the sitemap, and is left out of
//! search. It still appears where it is embedded, referenced or listed:
//! Gather listings, record references, embeds and the JSON API are
//! unchanged. The setting defaults to on, so a missing key behaves exactly
//! like every existing type today.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, user_holding};
use trovato_kernel::gather::{QueryContext, QueryDefinition, QueryDisplay};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// Every sitemap boundary list is keyed by the types that stay out of the
/// sitemap, so creating, turning off or removing a type's page renumbers the
/// chunks of a test in `sitemap_chunks_test` that reads the sitemap twice.
/// That target takes this turn, across processes, around its reads.
static EXCLUSIONS: common::SiteLock = common::SiteLock::new("sitemap_exclusions");

/// A fresh type of this test's own, with a body field, `has_page` as given,
/// created and removed inside the [`EXCLUSIONS`] turn, as most of the types
/// here have `has_page` off or have it turned off.
async fn fresh_type(app: &TestApp, has_page: Option<bool>) -> String {
    EXCLUSIONS.hold().await;
    let name = format!("b306page_{}", &Uuid::now_v7().simple().to_string()[20..]);
    let fields = vec![FieldDefinition::new("field_body", FieldType::TextLong).label("Body")];
    let mut settings = serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() });
    if let Some(has_page) = has_page {
        settings["has_page"] = serde_json::Value::Bool(has_page);
    }
    app.state
        .content_types()
        .create(&name, "Page probe", Some("has_page fixture"), settings)
        .await
        .expect("create the fixture type");

    let pool = app.db.clone();
    let registry = std::sync::Arc::clone(app.state.content_types());
    let machine_name = name.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        registry.invalidate(&machine_name);
    });
    name
}

async fn published_item(app: &TestApp, item_type: &str, title: &str, body_word: &str) -> Uuid {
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
                fields: Some(serde_json::json!({ "field_body": { "value": body_word } })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("has_page fixture".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// A missing `has_page` key reads as on, exactly like every type that existed
/// before this setting did.
#[test]
fn a_missing_has_page_key_reads_as_on() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app, None).await;
        assert!(
            app.state.content_types().has_page(&item_type),
            "a type with no has_page key has a page"
        );
    });
}

/// An unknown type name also reads as having a page: the registry's cache
/// miss defaults to on, not off.
#[test]
fn an_unknown_type_defaults_to_having_a_page() {
    run_test(async {
        let app = shared_app().await;
        let unknown = format!("b306unknown_{}", Uuid::now_v7().simple());
        assert!(app.state.content_types().has_page(&unknown));
    });
}

/// A type with `has_page: false`: a visitor gets 404 at the item's own
/// address; an administrator sees the page with a warning.
#[test]
fn a_no_page_type_answers_404_to_a_visitor_and_shows_a_warning_to_an_admin() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app, Some(false)).await;
        let item_id = published_item(app, &item_type, "Hidden Item", "hiddenword").await;

        let anon_response = app
            .request(
                Request::get(format!("/item/{item_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(anon_response.status(), StatusCode::NOT_FOUND);

        let (_, admin_cookies) = user_holding(app, "b306pageadmin", &["administer content"]).await;
        let admin_response = app
            .request_with_cookies(
                Request::get(format!("/item/{item_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &admin_cookies,
            )
            .await;
        assert_eq!(admin_response.status(), StatusCode::OK);
        let html = body_string(admin_response).await;
        assert!(
            html.contains("no standalone page")
                || html.to_lowercase().contains("no standalone page"),
            "an admin sees a warning explaining why: {html}"
        );
    });
}

/// A type with `has_page: true` (the default) answers normally.
#[test]
fn a_type_with_a_page_answers_normally() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app, Some(true)).await;
        let item_id = published_item(app, &item_type, "Visible Item", "visibleword").await;

        let response = app
            .request(
                Request::get(format!("/item/{item_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    });
}

/// The sitemap leaves out a type with no standalone page, and keeps a type
/// that has one.
///
/// Served on a site of the test's own: the default site's list of where its
/// chunks start, which a request made before this test's item existed may have
/// left empty for a minute, would hide the shown item (B575bq).
#[test]
fn sitemap_leaves_out_a_type_with_no_standalone_page() {
    run_test(async {
        let site = common::own_site::own_site("b575bq-own-page").await;
        let app = common::own_site::host_app();
        let hidden_type = fresh_type(app, Some(false)).await;
        let shown_type = fresh_type(app, Some(true)).await;
        for name in [&hidden_type, &shown_type] {
            common::ship_type(&app.db, name).await;
        }
        app.state.content_types().reload_from_db().await.unwrap();
        let (hidden_id, shown_id) = site
            .within(async {
                (
                    published_item(app, &hidden_type, "Sitemap Hidden", "x").await,
                    published_item(app, &shown_type, "Sitemap Shown", "x").await,
                )
            })
            .await;

        let index = body_string(app.request(site.get("/sitemap.xml")).await).await;
        let mut xml = String::new();
        for path in common::sitemap_chunk_paths(&index) {
            let response = app.request(site.get(&path)).await;
            assert_eq!(response.status(), StatusCode::OK);
            xml.push_str(&body_string(response).await);
        }
        assert!(
            !xml.contains(&hidden_id.to_string()),
            "a no-page item is not in the sitemap: {xml}"
        );
        assert!(
            xml.contains(&shown_id.to_string()),
            "a type with a page is still in the sitemap: {xml}"
        );
    });
}

/// What each search backend finds for `word`: the Pagefind export and the
/// Postgres full-text search both leave out a type with no standalone page.
async fn found(app: &TestApp, word: &str) -> (Vec<Uuid>, Vec<Uuid>) {
    let docs = trovato_kernel::cron::indexable_documents(&app.db, app.state.items())
        .await
        .expect("export");
    let pagefind = docs
        .iter()
        .filter(|d| trovato_kernel::cron::render_fragment(d).contains(word))
        .map(|d| d.id)
        .collect();
    let postgres = app
        .state
        .search()
        .search_unrecorded(
            word,
            &trovato_kernel::search::SearchVisibility::public([LIVE_STAGE_ID]),
            50,
            0,
        )
        .await
        .expect("search")
        .results
        .into_iter()
        .map(|r| r.id)
        .collect();
    (pagefind, postgres)
}

#[test]
fn search_leaves_out_a_type_with_no_standalone_page() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let hidden_type = fresh_type(app, Some(false)).await;
        let word = format!("b306hiddensearchword{}", Uuid::now_v7().simple());
        let hidden_id = published_item(app, &hidden_type, "Search Hidden", &word).await;

        let (pagefind, postgres) = found(app, &word).await;
        assert!(
            !pagefind.contains(&hidden_id),
            "the Pagefind export leaves out a no-page item"
        );
        assert!(
            !postgres.contains(&hidden_id),
            "Postgres search leaves out a no-page item"
        );
    });
}

#[test]
fn search_still_finds_a_type_with_a_page() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let shown_type = fresh_type(app, Some(true)).await;
        let word = format!("b306shownsearchword{}", Uuid::now_v7().simple());
        let shown_id = published_item(app, &shown_type, "Search Shown", &word).await;

        let (pagefind, postgres) = found(app, &word).await;
        assert!(pagefind.contains(&shown_id));
        assert!(postgres.contains(&shown_id));
    });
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

/// Saving the type's edit form with the box unchecked recomputes its items'
/// search vectors right away, and queues the type for the Pagefind index, the
/// same as a search switches save.
#[test]
fn saving_has_page_off_recomputes_vectors_and_queues_pagefind() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app, Some(true)).await;
        let word = format!("b306saveword{}", Uuid::now_v7().simple());
        let item_id = published_item(app, &item_type, "Save Probe", &word).await;

        let (_, cookies) = user_holding(app, "b306pagesaver", &["administer site"]).await;
        let path = format!("/admin/structure/types/{item_type}/edit");
        let get_response = app
            .request_with_cookies(Request::get(&path).body(Body::empty()).unwrap(), &cookies)
            .await;
        assert_eq!(get_response.status(), StatusCode::OK);
        let html = body_string(get_response).await;
        let token = input_value(&html, "_token").expect("a csrf token");
        let build_id = input_value(&html, "_form_build_id").expect("a form build id");

        let body = format!(
            "_token={}&_form_build_id={}&label={}&machine_name={item_type}&op=Save",
            urlencoding::encode(&token),
            urlencoding::encode(&build_id),
            urlencoding::encode("Page probe"),
        );
        let post_response = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri(&path)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(
            post_response.status().is_redirection(),
            "{}",
            post_response.status()
        );

        assert!(
            !app.state.content_types().has_page(&item_type),
            "has_page is now off"
        );

        // The *stored* column, not a fresh call to `item_search_vector`: the
        // function always reflects the type's current settings regardless of
        // whether `reindex_own_type` ran, so asserting on it would pass even if
        // the save handler's recompute call were deleted entirely. The stored
        // column only changes when something writes it.
        let vector_empty: bool = sqlx::query_scalar(
            "SELECT search_vector IS NULL OR search_vector = ''::tsvector \
             FROM item WHERE id = $1",
        )
        .bind(item_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(
            vector_empty,
            "saving has_page off recomputed the item's stored search vector to empty"
        );

        let queued: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM search_index_queue WHERE item_id = $1 AND reason = 'reindex'",
        )
        .bind(item_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(queued >= 1, "the item is queued for the Pagefind index");
    });
}

/// Config export and import carry `has_page` inside the type's settings, like
/// every other switch.
#[test]
fn config_export_and_import_carry_has_page() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app, Some(false)).await;

        let dir = std::env::temp_dir().join(format!(
            "trovato_b306_has_page_export_{}",
            Uuid::now_v7().simple()
        ));
        let export_result = trovato_kernel::config_storage::yaml::export_config(
            app.config_storage().as_ref(),
            &app.db,
            &dir,
            false,
        )
        .await;
        let exported = export_result.expect("export must succeed");
        assert!(exported.counts.get("item_type").copied().unwrap_or(0) > 0);

        let type_file = dir.join(format!("item_type.{item_type}.yml"));
        let contents = std::fs::read_to_string(&type_file)
            .unwrap_or_else(|e| panic!("expected {} to exist: {e}", type_file.display()));
        assert!(
            contents.contains("has_page"),
            "the exported type file carries has_page: {contents}"
        );

        // Flip it back on in the database, then import just this one type's
        // exported file: the whole export directory also holds every item and
        // translation in this shared test database, which a full import would
        // try to replay and which is not this test's business. A second,
        // smaller directory holding only the type's own file proves the
        // round trip without touching anything else.
        app.state
            .content_types()
            .replace(
                &item_type,
                "Page probe",
                Some("has_page fixture"),
                serde_json::json!({ "has_page": true }),
            )
            .await
            .expect("flip has_page back on");
        assert!(app.state.content_types().has_page(&item_type));

        let only_type_dir = std::env::temp_dir().join(format!(
            "trovato_b306_has_page_import_{}",
            Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&only_type_dir).unwrap();
        std::fs::copy(
            &type_file,
            only_type_dir.join(type_file.file_name().unwrap()),
        )
        .unwrap();
        std::fs::remove_dir_all(&dir).ok();

        let import_result = trovato_kernel::config_storage::yaml::import_config(
            app.config_storage().as_ref(),
            &app.db,
            &only_type_dir,
            false,
        )
        .await;
        std::fs::remove_dir_all(&only_type_dir).ok();
        import_result.expect("import must succeed");

        let settings: serde_json::Value =
            sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
                .bind(&item_type)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            settings.get("has_page"),
            Some(&serde_json::Value::Bool(false))
        );
    });
}

/// Out of scope: a Gather listing over the type, and an item loaded the way a
/// referring item's reference resolution does, still show a no-page item.
#[test]
fn gather_and_a_referring_item_still_show_a_no_page_item() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app, Some(false)).await;
        let item_id = published_item(app, &item_type, "Still Listed", "x").await;

        let definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(item_type.clone()),
            ..Default::default()
        };
        // An ordinary visitor, who has none of the administrator's exemption
        // from the no-page 404.
        let context = QueryContext {
            viewer: Some(trovato_kernel::tap::UserContext::authenticated(
                Uuid::now_v7(),
                vec!["access content".to_string()],
            )),
            ..QueryContext::default()
        };
        let result = app
            .state
            .gather()
            .execute_definition(
                &definition,
                &QueryDisplay::default(),
                1,
                std::collections::HashMap::new(),
                LIVE_STAGE_ID,
                &context,
            )
            .await
            .expect("gather query");
        let serialized = serde_json::to_string(&result.items).unwrap();
        assert!(
            serialized.contains(&item_id.to_string()),
            "a Gather listing over the type still shows the item: {serialized}"
        );

        // The same load a referring item's reference resolution uses
        // (`ItemService::load`, not `load_for_view`) is unaffected by
        // `has_page`: only `view_item` gates on it.
        let loaded = app
            .state
            .items()
            .load(item_id)
            .await
            .expect("load")
            .expect("the item still loads for reference resolution");
        assert_eq!(loaded.id, item_id);
    });
}
