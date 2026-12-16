#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The sitemap is an index of bounded chunks (B501).
//!
//! `/sitemap.xml` lists `/sitemap-items-<n>.xml` chunks and
//! `/sitemap-pages.xml`. Every item test runs inside a site of its own (a
//! fresh `tenant`), so the counts are exact however many items other tests
//! left in the shared database; the chunk size is passed in, 3 here, as
//! production passes 50,000.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::gather::types::{GatherQuery, QueryDefinition, QueryDisplay};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::routes::sitemap::{chunk_xml, index_xml, pages_xml};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{Scope, scope};
use uuid::Uuid;

/// 2023-11-14 and a day each: every item gets a `lastmod` of its own.
const DAY: i64 = 86_400;
const FIRST_CHANGE: i64 = 1_700_000_000;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A site nothing else uses, removed with everything on it when the test ends.
async fn site(app: &TestApp) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(format!("b501-{}", id.simple()))
        .execute(&app.db)
        .await
        .expect("create a site");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "UPDATE item SET current_revision_id = NULL WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&db).await;
        }
        // The boundary lists the site's sitemap requests cached.
        let redis = redis::Client::open(trovato_test_utils::env::redis_url()).expect("redis");
        if let Ok(mut conn) = redis.get_multiplexed_async_connection().await {
            let keys: Vec<String> = redis::cmd("KEYS")
                .arg(format!("t:{id}:*"))
                .query_async(&mut conn)
                .await
                .unwrap_or_default();
            for key in keys {
                let _: Result<(), _> = redis::cmd("DEL").arg(key).query_async(&mut conn).await;
            }
        }
    });
    id
}

/// `fut` inside site `tenant`'s request scope, boxed to keep the test's stack
/// small.
async fn on<F: std::future::Future>(tenant: Uuid, fut: F) -> F::Output {
    scope(
        Scope {
            tenant,
            network_host: false,
        },
        Box::pin(fut),
    )
    .await
}

/// Every boundary list is keyed by the types set to stay out of the sitemap, so
/// a test that creates such a type (a writer) would rebuild the list under a
/// test that changes rows between two reads (a reader) and renumber its chunks.
/// A turn that holds across processes: a writer in the other copy renumbers the
/// chunks the same way.
static EXCLUSIONS: common::SiteLock = common::SiteLock::new("sitemap_exclusions");

/// A type name no other test or copy uses: the prefix and 12 random hex digits.
fn own(prefix: &str) -> String {
    format!("{prefix}_{}", &Uuid::now_v7().simple().to_string()[20..])
}

/// A type of this test's own, removed when it ends.
async fn item_type(app: &TestApp, name: &str, settings: serde_json::Value) {
    app.cleanup_content_type_on_exit(name);
    // Run first, before the type row goes: the items of the type, which the
    // site's own cleanup would remove too late.
    let db = app.db.clone();
    let owned = name.to_string();
    defer_cleanup(move || async move {
        for sql in [
            "UPDATE item SET current_revision_id = NULL WHERE type = $1",
            "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE type = $1)",
            "DELETE FROM item WHERE type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&db).await;
        }
    });
    app.state
        .content_types()
        .replace(name, name, None, settings)
        .await
        .expect("create the type");
}

/// A published Live item on site `tenant`, changed `changed`.
async fn item(
    app: &TestApp,
    tenant: Uuid,
    item_type: &str,
    changed: i64,
    fields: serde_json::Value,
) -> Uuid {
    let id = on(
        tenant,
        app.state.items().create(
            CreateItem {
                item_type: item_type.to_string(),
                title: "Chunk fixture".to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        ),
    )
    .await
    .expect("create item")
    .id;
    set_changed(app, id, changed).await;
    id
}

async fn set_changed(app: &TestApp, id: Uuid, changed: i64) {
    sqlx::query("UPDATE item SET changed = $2 WHERE id = $1")
        .bind(id)
        .bind(changed)
        .execute(&app.db)
        .await
        .expect("set changed");
}

async fn body(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8(bytes.to_vec()).expect("utf-8")
}

/// The text of every `<tag>` in `xml`, in order.
fn texts<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    xml.split(&open)
        .skip(1)
        .filter_map(|part| part.split(&close).next())
        .collect()
}

/// The ids of the items a chunk lists, in order.
fn listed(xml: &str) -> Vec<Uuid> {
    texts(xml, "loc")
        .iter()
        .filter_map(|loc| loc.rsplit("/item/").next())
        .filter_map(|id| Uuid::parse_str(id).ok())
        .collect()
}

/// Chunk `n` of `size` on `tenant` as the ids it lists, `None` for a 404.
async fn chunk(app: &TestApp, tenant: Uuid, n: usize, size: usize) -> Option<Vec<Uuid>> {
    let response = on(tenant, chunk_xml(&app.state, n, size)).await;
    if response.status() == StatusCode::NOT_FOUND {
        return None;
    }
    assert_eq!(response.status(), StatusCode::OK);
    Some(listed(&body(response).await))
}

/// Eight items changed a day apart, oldest first.
async fn eight_items(app: &TestApp, tenant: Uuid, item_type: &str) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for day in 0..8 {
        ids.push(
            item(
                app,
                tenant,
                item_type,
                FIRST_CHANGE + day * DAY,
                serde_json::json!({}),
            )
            .await,
        );
    }
    ids
}

#[test]
fn the_index_lists_one_chunk_per_chunk_size_items_with_the_newest_change() {
    run_test(async {
        let b501_index = own("b501_index");
        let app = shared_app().await;
        let tenant = site(app).await;
        item_type(app, &b501_index, serde_json::json!({ "fields": [] })).await;
        eight_items(app, tenant, &b501_index).await;

        let response = on(tenant, index_xml(&app.state, 3)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/xml; charset=utf-8"
        );
        let xml = body(response).await;

        assert!(xml.contains("<sitemapindex "), "{xml}");
        let chunks: Vec<&str> = texts(&xml, "loc")
            .into_iter()
            .filter(|loc| loc.contains("/sitemap-items-"))
            .collect();
        assert_eq!(chunks.len(), 3, "{xml}");
        assert!(chunks[0].ends_with("/sitemap-items-1.xml"), "{xml}");
        assert!(chunks[2].ends_with("/sitemap-items-3.xml"), "{xml}");
        // The newest change of each chunk: days 7, 4 and 1.
        let day = |n: i64| {
            chrono::DateTime::from_timestamp(FIRST_CHANGE + n * DAY, 0)
                .unwrap()
                .format("%Y-%m-%d")
                .to_string()
        };
        assert_eq!(
            texts(&xml, "lastmod"),
            vec![day(7), day(4), day(1)],
            "{xml}"
        );
    });
}

#[test]
fn the_chunks_together_list_each_item_once_newest_change_first() {
    run_test(async {
        let b501_once = own("b501_once");
        let app = shared_app().await;
        let tenant = site(app).await;
        item_type(app, &b501_once, serde_json::json!({ "fields": [] })).await;
        let ids = eight_items(app, tenant, &b501_once).await;

        let newest_first: Vec<Uuid> = ids.iter().rev().copied().collect();
        assert_eq!(
            chunk(app, tenant, 1, 3).await,
            Some(newest_first[0..3].to_vec())
        );
        assert_eq!(
            chunk(app, tenant, 2, 3).await,
            Some(newest_first[3..6].to_vec())
        );
        assert_eq!(
            chunk(app, tenant, 3, 3).await,
            Some(newest_first[6..8].to_vec())
        );
        assert_eq!(
            chunk(app, tenant, 4, 3).await,
            None,
            "past the end is a 404"
        );
    });
}

#[test]
fn an_item_edited_between_two_chunk_reads_is_not_listed_twice() {
    run_test(async {
        let b501_edit = own("b501_edit");
        EXCLUSIONS.hold_shared().await;
        let app = shared_app().await;
        let tenant = site(app).await;
        item_type(app, &b501_edit, serde_json::json!({ "fields": [] })).await;
        let ids = eight_items(app, tenant, &b501_edit).await;

        let mut seen = chunk(app, tenant, 1, 3).await.expect("chunk 1");
        // The oldest item is edited: it is now the newest, ahead of chunk 1,
        // and is listed once the list is built again.
        set_changed(app, ids[0], FIRST_CHANGE + 9 * DAY).await;
        seen.extend(chunk(app, tenant, 2, 3).await.expect("chunk 2"));
        seen.extend(chunk(app, tenant, 3, 3).await.expect("chunk 3"));

        let others: Vec<Uuid> = ids[1..].iter().rev().copied().collect();
        assert_eq!(seen, others, "every other item once, newest change first");
    });
}

#[test]
fn a_chunk_never_lists_more_than_the_chunk_size() {
    run_test(async {
        let b501_limit = own("b501_limit");
        EXCLUSIONS.hold_shared().await;
        let app = shared_app().await;
        let tenant = site(app).await;
        item_type(app, &b501_limit, serde_json::json!({ "fields": [] })).await;
        let ids = eight_items(app, tenant, &b501_limit).await;

        assert!(chunk(app, tenant, 2, 3).await.is_some());
        // The oldest item is moved into the range of chunk 2, which now holds
        // four rows between its keys.
        set_changed(app, ids[0], FIRST_CHANGE + 3 * DAY + 3600).await;
        let second = chunk(app, tenant, 2, 3).await.expect("chunk 2");
        assert_eq!(second.len(), 3, "{second:?}");
    });
}

#[test]
fn a_type_left_out_of_the_sitemap_lists_none_of_its_items() {
    run_test(async {
        let b501_listed = own("b501_listed");
        let b501_hidden = own("b501_hidden");
        EXCLUSIONS.hold().await;
        let app = shared_app().await;
        let tenant = site(app).await;
        item_type(app, &b501_listed, serde_json::json!({ "fields": [] })).await;
        item_type(
            app,
            &b501_hidden,
            serde_json::json!({ "fields": [], "sitemap": false }),
        )
        .await;
        let shown = item(
            app,
            tenant,
            &b501_listed,
            FIRST_CHANGE,
            serde_json::json!({}),
        )
        .await;
        item(
            app,
            tenant,
            &b501_hidden,
            FIRST_CHANGE + DAY,
            serde_json::json!({}),
        )
        .await;

        assert_eq!(chunk(app, tenant, 1, 3).await, Some(vec![shown]));
        assert_eq!(
            chunk(app, tenant, 2, 3).await,
            None,
            "the hidden item is no chunk of its own"
        );
    });
}

#[test]
fn an_item_whose_exclusion_field_is_checked_is_left_out_and_its_siblings_are_not() {
    run_test(async {
        let b501_flag = own("b501_flag");
        let app = shared_app().await;
        let tenant = site(app).await;
        item_type(
            app,
            &b501_flag,
            serde_json::json!({
                "sitemap_exclude_field": "hide",
                "fields": [{
                    "field_name": "hide", "field_type": "Boolean", "label": "Hide",
                    "required": false, "cardinality": 1, "settings": {}, "personal_data": false
                }],
            }),
        )
        .await;
        let hidden = item(
            app,
            tenant,
            &b501_flag,
            FIRST_CHANGE,
            serde_json::json!({ "hide": true }),
        )
        .await;
        let unchecked = item(
            app,
            tenant,
            &b501_flag,
            FIRST_CHANGE + DAY,
            serde_json::json!({ "hide": false }),
        )
        .await;
        let unset = item(
            app,
            tenant,
            &b501_flag,
            FIRST_CHANGE + 2 * DAY,
            serde_json::json!({}),
        )
        .await;
        // A stored empty string, which a cast to boolean would refuse.
        let empty = item(
            app,
            tenant,
            &b501_flag,
            FIRST_CHANGE + 3 * DAY,
            serde_json::json!({ "hide": "" }),
        )
        .await;

        // The wrapped shape `{"value": true}` some writers store.
        let wrapped = item(
            app,
            tenant,
            &b501_flag,
            FIRST_CHANGE + 4 * DAY,
            serde_json::json!({ "hide": { "value": true } }),
        )
        .await;

        let listed = chunk(app, tenant, 1, 10).await.expect("chunk 1");
        assert!(!listed.contains(&hidden), "{listed:?}");
        assert!(!listed.contains(&wrapped), "{listed:?}");
        assert_eq!(listed, vec![empty, unset, unchecked]);
    });
}

/// A URL alias, `path` for `source`, on the default site; removed when the
/// test ends.
async fn alias(app: &TestApp, source: &str, path: &str) {
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed, tenant_id) \
         VALUES ($1, $2, $3, 'en', $4, 0, 0, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(source)
    .bind(path)
    .bind(LIVE_STAGE_ID)
    .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
    .execute(&app.db)
    .await
    .expect("create alias");
    let (db, source) = (app.db.clone(), source.to_string());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(source)
            .execute(&db)
            .await;
    });
}

fn gather(id: &str, canonical: &str, permission: Option<&str>) -> GatherQuery {
    GatherQuery {
        query_id: id.to_string(),
        label: "Sitemap page".to_string(),
        description: None,
        definition: QueryDefinition {
            base_table: "item".to_string(),
            access: permission.map(|p| {
                serde_json::from_value(serde_json::json!({ "permission": p })).expect("access")
            }),
            ..Default::default()
        },
        display: QueryDisplay {
            canonical_url: Some(canonical.to_string()),
            ..Default::default()
        },
        plugin: "core".to_string(),
        created: 0,
        changed: 0,
    }
}

#[test]
fn the_pages_sitemap_lists_the_gather_pages_an_anonymous_visitor_may_run() {
    run_test(async {
        let app = shared_app().await;
        let run = Uuid::now_v7().simple().to_string();
        let open = format!("/conferences-{run}");
        let gated = format!("/members-{run}");
        let argument = format!("/topics-{run}/{{slug}}");
        for (id, canonical, permission) in [
            (format!("b501-open-{run}"), &open, None),
            (format!("b501-gated-{run}"), &gated, Some("administer site")),
            (format!("b501-arg-{run}"), &argument, None),
        ] {
            app.state
                .gather()
                .register_query(gather(&id, canonical, permission))
                .await
                .expect("register gather");
            let (db, state) = (app.db.clone(), app.state.clone());
            defer_cleanup(move || async move {
                let _ = state.gather().delete_query(&id).await;
                let _ = sqlx::query("DELETE FROM redirect WHERE source = $1")
                    .bind(format!("/gather/{id}"))
                    .execute(&db)
                    .await;
            });
        }

        // Only an address a URL alias sends to the gather serves the page.
        for (id, path) in [
            (format!("b501-open-{run}"), &open),
            (format!("b501-gated-{run}"), &gated),
        ] {
            alias(app, &format!("/gather/{id}"), path).await;
        }
        let unserved = format!("/unserved-{run}");
        let id = format!("b501-unserved-{run}");
        app.state
            .gather()
            .register_query(gather(&id, &unserved, None))
            .await
            .expect("register gather");
        let state = app.state.clone();
        defer_cleanup(move || async move {
            let _ = state.gather().delete_query(&id).await;
        });

        let response = pages_xml(&app.state).await;
        assert_eq!(response.status(), StatusCode::OK);
        let xml = body(response).await;
        assert!(xml.contains(&format!("{open}</loc>")), "{xml}");
        assert!(
            !xml.contains(&gated),
            "a gather anonymous may not run is listed: {xml}"
        );
        assert!(
            !xml.contains(&unserved),
            "a canonical address nothing serves is listed: {xml}"
        );
        assert!(
            !xml.contains(&format!("topics-{run}")),
            "a gather with an argument is listed: {xml}"
        );

        let index = body(index_xml(&app.state, 3).await).await;
        assert!(index.contains("/sitemap-pages.xml</loc>"), "{index}");
    });
}

#[test]
fn the_routes_serve_the_index_and_refuse_a_chunk_that_is_no_number() {
    run_test(async {
        let app = shared_app().await;
        for (path, status) in [
            ("/sitemap.xml", StatusCode::OK),
            ("/sitemap-pages.xml", StatusCode::OK),
            ("/sitemap-items-0.xml", StatusCode::NOT_FOUND),
            ("/sitemap-items-x.xml", StatusCode::NOT_FOUND),
            ("/sitemap-items-999999.xml", StatusCode::NOT_FOUND),
        ] {
            let response = app
                .request(Request::get(path).body(Body::empty()).unwrap())
                .await;
            assert_eq!(response.status(), status, "{path}");
        }
    });
}

/// A type with a checkbox field and a text field, for the content type form.
async fn form_type(app: &TestApp, name: &str) {
    item_type(
        app,
        name,
        serde_json::json!({ "fields": [
            { "field_name": "hide", "field_type": "Boolean", "label": "Hide", "required": false,
              "cardinality": 1, "settings": {}, "personal_data": false },
            { "field_name": "note", "field_type": "TextLong", "label": "Note", "required": false,
              "cardinality": 1, "settings": {}, "personal_data": false },
        ] }),
    )
    .await;
}

/// The edit form of `name` as an administrator, posted with `extra` after the
/// form's own fields; the response and the cookies.
async fn post_type_form(app: &TestApp, name: &str, extra: &str) -> axum::response::Response {
    let cookies = app
        .create_and_login_admin(
            &common::username("b501form"),
            "correct-horse-battery-staple",
            &format!("{}@test.local", common::username("b501form")),
        )
        .await;
    let path = format!("/admin/structure/types/{name}/edit");
    let page = app
        .request_with_cookies(Request::get(&path).body(Body::empty()).unwrap(), &cookies)
        .await;
    let cookies = [cookies.clone(), common::extract_cookies(&page)].join("; ");
    let html = body(page).await;
    let form = common::form_in(&html, "content_type_form").expect("the form is on the page");
    assert!(
        form.contains("List this type&#x27;s pages in the sitemap")
            || form.contains("List this type's pages in the sitemap"),
        "the form offers the type switch"
    );
    let post = format!(
        "{}&label=Form+type&machine_name={name}&title_label=Title{extra}",
        common::form_fields(&html, "content_type_form")
    );
    app.request_with_cookies(
        Request::post(&path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(post))
            .unwrap(),
        &cookies,
    )
    .await
}

async fn stored_settings(app: &TestApp, name: &str) -> serde_json::Value {
    sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
        .bind(name)
        .fetch_one(&app.db)
        .await
        .expect("the type has a row")
}

#[test]
fn the_content_type_form_saves_both_sitemap_settings() {
    run_test(async {
        let b501_form_saved = own("b501_form_saved");
        EXCLUSIONS.hold().await;
        let app = shared_app().await;
        form_type(app, &b501_form_saved).await;

        // `sitemap` is left unchecked, which a browser sends as nothing.
        let response = post_type_form(app, &b501_form_saved, "&sitemap_exclude_field=hide").await;
        assert!(response.status().is_redirection(), "{}", response.status());

        let settings = stored_settings(app, &b501_form_saved).await;
        assert_eq!(settings["sitemap"], false, "{settings}");
        assert_eq!(settings["sitemap_exclude_field"], "hide", "{settings}");
    });
}

#[test]
fn the_content_type_form_refuses_a_field_that_is_not_a_checkbox() {
    run_test(async {
        let b501_form_refused = own("b501_form_refused");
        let app = shared_app().await;
        form_type(app, &b501_form_refused).await;

        let response = post_type_form(
            app,
            &b501_form_refused,
            "&sitemap=1&sitemap_exclude_field=note",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "the form is shown again");
        let html = body(response).await;
        assert!(
            html.contains("Choose one of this content type&#x27;s checkbox fields.")
                || html.contains("Choose one of this content type's checkbox fields."),
            "the inline error is missing: {html}"
        );
        let settings = stored_settings(app, &b501_form_refused).await;
        assert!(
            settings.get("sitemap_exclude_field").is_none(),
            "{settings}"
        );
    });
}

#[test]
fn an_item_written_while_the_boundary_list_is_cached_is_listed_at_once() {
    run_test(async {
        let b501_rebuild = own("b501_rebuild");
        EXCLUSIONS.hold_shared().await;
        let app = shared_app().await;
        let tenant = site(app).await;
        item_type(app, &b501_rebuild, serde_json::json!({ "fields": [] })).await;
        let mut ids = eight_items(app, tenant, &b501_rebuild).await;
        chunk(app, tenant, 1, 3)
            .await
            .expect("builds the boundary list");

        // The new item is above every key of the cached list, so it is listed
        // at once; it makes chunk 1 one row too long, which leaves out chunk 1's
        // oldest row until the list is rebuilt, and no other item.
        let newest = item(
            app,
            tenant,
            &b501_rebuild,
            FIRST_CHANGE + 9 * DAY,
            serde_json::json!({}),
        )
        .await;
        let mut seen = Vec::new();
        for n in 1..=4 {
            seen.extend(chunk(app, tenant, n, 3).await.unwrap_or_default());
        }
        ids.reverse();
        ids.remove(2);
        ids.insert(0, newest);
        assert_eq!(seen, ids, "the new item once, the others in order");
    });
}

#[test]
fn a_site_with_nothing_to_list_keeps_its_empty_list_instead_of_walking_again() {
    run_test(async {
        let b501_nothing = own("b501_nothing");
        EXCLUSIONS.hold().await;
        let app = shared_app().await;
        let tenant = site(app).await;
        item_type(
            app,
            &b501_nothing,
            serde_json::json!({ "fields": [], "sitemap": false }),
        )
        .await;
        item(
            app,
            tenant,
            &b501_nothing,
            FIRST_CHANGE,
            serde_json::json!({}),
        )
        .await;
        assert_eq!(chunk(app, tenant, 1, 3).await, None);

        // Unexcluded by hand, behind the list's back: only a second walk would
        // see it, and the cached empty list answers instead.
        sqlx::query("UPDATE item SET type = 'page' WHERE tenant_id = $1")
            .bind(tenant)
            .execute(&app.db)
            .await
            .expect("retype");
        assert_eq!(chunk(app, tenant, 1, 3).await, None);
    });
}
