#![allow(clippy::unwrap_used, clippy::expect_used)]
//! An exact URL alias wins over a gather route pattern, and a gather tile can
//! take the arguments of the gather route page it is shown on (B415a).
//!
//! Every gather display route, `/trips/{year}` included, is a real route, and
//! aliases were looked up only for a request no route matched. So
//! `/trips/paris-2026`, an item's alias, was answered by the `/trips/{year}`
//! gather with `year = paris-2026`: an empty listing where the item belonged.
//! An exact alias on the viewer's stage, in the viewer's language (or the
//! site's default language), now serves its target first; a path with no
//! alias is still the gather's, rows or none.
//!
//! A `gather_query` tile ran its gather with no arguments wherever it was
//! placed. With `"route_args": true` in its config it runs with the arguments
//! of the gather route page it is shown on; without it, or on a page that is
//! no gather route, it renders as before.
//!
//! Requires Postgres and Redis; runs in CI. The app serves the gathers' own
//! routes (`TestApp::for_site`), which the shared app leaves out.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use trovato_kernel::gather::types::GatherQuery;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::CreateTile;
use trovato_kernel::models::{CreateItem, CreateUrlAlias, Item, UrlAlias};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// One app for the file, serving the gathers' own routes as `main` does.
/// Gathers registered later are routed too: registering one rebuilds the
/// live routes.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(TestApp::for_site(|_| {})))
            .join()
            .expect("gather route alias app init thread panicked")
    })
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn unique() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A trips gather and the address it is routed under, all removed when the
/// test ends.
struct Trips {
    /// The routes' common prefix, `/b415-trips-<unique>`.
    prefix: String,
    /// In the title of every row the gather lists, and no other item's.
    tag: String,
    query_id: String,
}

/// A gather over conferences whose title holds a fresh tag, filtered by the
/// `year` and `month` URL arguments (the `field_city` and `field_country`
/// fields hold them here), routed at `{prefix}/{year}` and
/// `{prefix}/{year}/{mon}`, and three rows: two in May 2031, one in June.
/// The month's segment is named `mon` and mapped to the gather's `month`, so
/// a tile filters by month only if it gets the mapped arguments, not just the
/// raw segments.
async fn trips(app: &TestApp) -> Trips {
    app.ensure_conference_type().await;
    let stamp = unique();
    let prefix = format!("/b415-trips-{stamp}");
    let tag = format!("B415T{stamp}");
    let query_id = format!("b415_trips_{stamp}");
    let query: GatherQuery = serde_json::from_value(serde_json::json!({
        "query_id": query_id,
        "label": "Trips",
        "definition": {
            "base_table": "item",
            "item_type": "conference",
            "filters": [
                { "field": "title", "operator": "contains", "value": tag },
                { "field": "fields.field_city", "operator": "equals", "value": { "url_arg": "year" } },
                { "field": "fields.field_country", "operator": "equals", "value": { "url_arg": "month" } }
            ],
            "sorts": [{ "field": "title", "direction": "asc", "nulls": null }]
        },
        "display": {
            "format": "list",
            "items_per_page": 20,
            "routes": [
                {
                    "path": format!("{prefix}/{{year}}"),
                    "params": [{ "segment": "year", "param": "year" }]
                },
                {
                    "path": format!("{prefix}/{{year}}/{{mon}}"),
                    "params": [
                        { "segment": "year", "param": "year" },
                        { "segment": "mon", "param": "month" }
                    ]
                }
            ]
        },
        "plugin": "core"
    }))
    .expect("gather deserializes");
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register gather");
    let id = query_id.clone();
    let state = app.state.clone();
    defer_cleanup(move || async move {
        let _ = state.gather().delete_query(&id).await;
    });

    for (place, year, month) in [
        ("Lisbon", "2031", "05"),
        ("Porto", "2031", "05"),
        ("Rome", "2031", "06"),
    ] {
        let id = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "conference".to_string(),
                    title: format!("{tag} {place}"),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({
                        "field_start_date": "2026-05-01",
                        "field_end_date": "2026-05-02",
                        "field_city": year,
                        "field_country": month,
                    })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("b415a trips".to_string()),
                },
                &admin(),
            )
            .await
            .expect("create trip")
            .id;
        let state = app.state.clone();
        defer_cleanup(move || async move {
            state.items().delete(id, &admin()).await.ok();
        });
    }

    Trips {
        prefix,
        tag,
        query_id,
    }
}

/// A published Live page titled `title`, removed when the test ends.
async fn page(app: &TestApp, title: &str) -> Uuid {
    let item = Item::create(
        &app.db,
        CreateItem {
            item_type: "page".to_string(),
            title: title.to_string(),
            author_id: Uuid::nil(),
            status: Some(1),
            promote: None,
            sticky: None,
            fields: None,
            stage_id: Some(LIVE_STAGE_ID),
            language: Some("en".to_string()),
            log: None,
        },
    )
    .await
    .expect("create page");
    let pool = app.db.clone();
    let id = item.id;
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = Item::delete(&pool, id).await;
    });
    id
}

/// `alias` for `/item/{item}` in `language` on `stage`, removed when the test
/// ends.
async fn alias(app: &TestApp, item: Uuid, alias: &str, language: &str, stage: Uuid) {
    let created = UrlAlias::create(
        &app.db,
        CreateUrlAlias {
            source: format!("/item/{item}"),
            alias: alias.to_string(),
            language: Some(language.to_string()),
            stage_id: Some(stage),
        },
    )
    .await
    .expect("create alias");
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = UrlAlias::delete(&pool, created.id).await;
    });
}

async fn get_as(app: &TestApp, path: &str, cookies: Option<&str>) -> (StatusCode, String) {
    let request = Request::get(path);
    let response = match cookies {
        Some(cookies) => {
            app.request_with_cookies(
                request
                    .header("x-forwarded-for", common::test_ip_for(cookies))
                    .body(Body::empty())
                    .unwrap(),
                cookies,
            )
            .await
        }
        None => app.request(request.body(Body::empty()).unwrap()).await,
    };
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn get(app: &TestApp, path: &str) -> (StatusCode, String) {
    get_as(app, path, None).await
}

/// Whether `html` is the trips gather's own page listing no rows: what a
/// gather route renders for an argument nothing matches.
fn is_empty_gather(html: &str, trips: &Trips) -> bool {
    html.contains(&format!("data-query-id=\"{}\"", trips.query_id))
        && html.contains("class=\"gather-empty\"")
}

/// The place names of the trips `html` lists, in the order listed.
fn listed(html: &str, tag: &str) -> Vec<&'static str> {
    let mut found: Vec<(usize, &'static str)> = ["Lisbon", "Porto", "Rome"]
        .into_iter()
        .filter_map(|place| html.find(&format!("{tag} {place}")).map(|at| (at, place)))
        .collect();
    found.sort_unstable();
    found.into_iter().map(|(_, place)| place).collect()
}

/// The markup of the tile `machine_name` on `html`, from its wrapper to its
/// "More" link. Empty when the page has no such tile.
fn tile_html<'a>(html: &'a str, machine_name: &str) -> &'a str {
    let Some(start) = html.find(&format!("id=\"tile-{machine_name}\"")) else {
        return "";
    };
    let rest = &html[start..];
    let end = rest.find("tile-gather__more").unwrap_or(rest.len());
    &rest[..end]
}

/// The reproduction: an item aliased under a gather route's prefix is served
/// at its alias, and every other value of the route's argument is still the
/// gather's, an empty one included.
#[test]
fn an_exact_alias_wins_over_a_gather_route() {
    run_test(async {
        let app = app();
        let trips = trips(app).await;
        let stamp = unique();
        let title = format!("Paris trip {stamp}");
        let item = page(app, &title).await;
        let path = format!("{}/paris-2026", trips.prefix);
        alias(app, item, &path, "en", LIVE_STAGE_ID).await;

        let (status, html) = get(app, &path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(
            html.contains(&title),
            "{path} serves the aliased item, not the gather for year paris-2026"
        );
        assert!(
            !is_empty_gather(&html, &trips),
            "{path} is not the gather's empty listing"
        );

        // No alias: the gather, with its rows.
        let year = format!("{}/2031", trips.prefix);
        let (status, html) = get(app, &year).await;
        assert_eq!(status, StatusCode::OK, "{year}");
        assert_eq!(
            listed(&html, &trips.tag),
            vec!["Lisbon", "Porto", "Rome"],
            "{year}"
        );

        // No alias and no rows: still the gather, empty, and a 200.
        let empty = format!("{}/2032", trips.prefix);
        let (status, html) = get(app, &empty).await;
        assert_eq!(status, StatusCode::OK, "{empty}");
        assert!(
            is_empty_gather(&html, &trips),
            "{empty} is the empty gather"
        );
        assert!(!html.contains(&title), "{empty} is not the item");
    });
}

/// Under a language prefix: an alias in the site's default language, or in
/// the prefix's own language, wins; an alias in a language the request is not
/// in does not, and a path with no alias is the gather's.
#[test]
fn an_alias_wins_in_its_own_language_only() {
    run_test(async {
        let app = app();
        let trips = trips(app).await;
        let stamp = unique();

        // An alias in the default language wins under `/it` too: every page
        // can be read under every prefix.
        let paris = format!("Paris trip {stamp}");
        let paris_item = page(app, &paris).await;
        let paris_path = format!("{}/paris-2026", trips.prefix);
        alias(app, paris_item, &paris_path, "en", LIVE_STAGE_ID).await;
        let (status, html) = get(app, &format!("/it{paris_path}")).await;
        assert_eq!(status, StatusCode::OK, "/it{paris_path}");
        assert!(
            html.contains(&paris),
            "/it{paris_path} serves the item aliased in the default language"
        );

        // An Italian alias wins under `/it`, and not without the prefix,
        // where the request is in English.
        let roma = format!("Roma trip {stamp}");
        let roma_item = page(app, &roma).await;
        let roma_path = format!("{}/roma-2027", trips.prefix);
        alias(app, roma_item, &roma_path, "it", LIVE_STAGE_ID).await;
        let (status, html) = get(app, &format!("/it{roma_path}")).await;
        assert_eq!(status, StatusCode::OK, "/it{roma_path}");
        assert!(
            html.contains(&roma),
            "/it{roma_path} serves the item aliased in Italian"
        );
        let (status, html) = get(app, &roma_path).await;
        assert_eq!(status, StatusCode::OK, "{roma_path}");
        assert!(
            !html.contains(&roma) && is_empty_gather(&html, &trips),
            "{roma_path} in English is the gather: an Italian alias does not win there"
        );

        // No alias under the prefix: the gather.
        let (status, html) = get(app, &format!("/it{}/2032", trips.prefix)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            is_empty_gather(&html, &trips),
            "/it…/2032 is the empty gather"
        );
        let (status, html) = get(app, &format!("/it{}/2031", trips.prefix)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed(&html, &trips.tag), vec!["Lisbon", "Porto", "Rome"]);
    });
}

/// A CSRF token for this session, from a page that carries one.
async fn csrf(app: &TestApp, cookies: &str) -> String {
    let (_, html) = get_as(app, "/user/profile", Some(cookies)).await;
    let pos = html.find("csrf-token").expect("csrf-token meta tag");
    let start = html[pos..].find("content=\"").map(|p| pos + p + 9).unwrap();
    let end = html[start..].find('"').map(|p| start + p).unwrap();
    html[start..end].to_string()
}

/// An alias on an internal stage wins for a viewer reading that stage, and
/// for no one else.
#[test]
fn an_alias_on_a_stage_wins_for_its_readers_only() {
    run_test(async {
        let app = app();
        let trips = trips(app).await;
        let stamp = unique();

        let stage = common::create_test_stage(app, "b415a").await;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM url_alias WHERE stage_id = $1",
                "DELETE FROM stage_config WHERE tag_id = $1",
                "DELETE FROM category_tag WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(stage).execute(&pool).await;
            }
        });

        let title = format!("Staged trip {stamp}");
        let item = page(app, &title).await;
        let path = format!("{}/staged-2028", trips.prefix);
        alias(app, item, &path, "en", stage).await;

        // Anonymous visitors read Live, where there is no alias.
        let (status, html) = get(app, &path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(
            !html.contains(&title) && is_empty_gather(&html, &trips),
            "{path} is the gather on Live: the stage's alias does not win there"
        );

        // A viewer who may use stages, reading the stage.
        let (user, cookies) =
            common::user_holding(app, "b415stage", &["access content", "use stages"]).await;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(user)
                .execute(&pool)
                .await;
        });

        // Not switched to it yet: Live, the gather.
        let (_, html) = get_as(app, &path, Some(&cookies)).await;
        assert!(
            !html.contains(&title),
            "{path} is the gather before the viewer switches to the stage"
        );

        let token = csrf(app, &cookies).await;
        let switched = app
            .request_with_cookies(
                Request::post("/admin/stage/switch")
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", common::test_ip_for(&cookies))
                    .header("x-csrf-token", token)
                    .body(Body::from(
                        serde_json::json!({ "stage_id": stage.to_string() }).to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await
            .status();
        assert!(switched.is_success(), "switch to the stage: {switched}");

        let (status, html) = get_as(app, &path, Some(&cookies)).await;
        assert_eq!(status, StatusCode::OK, "{path} on the stage");
        assert!(
            html.contains(&title),
            "{path} serves the item for a viewer reading the stage its alias is on"
        );
        let (_, html) = get_as(app, &format!("{}/2032", trips.prefix), Some(&cookies)).await;
        assert!(
            is_empty_gather(&html, &trips),
            "a path with no alias is the gather on the stage too"
        );
    });
}

/// A gather tile, `machine_name`, listing the trips gather, shown in the
/// sidebar under the trips prefix and on the gather's own page only, removed
/// when the test ends.
async fn trips_tile(app: &TestApp, trips: &Trips, machine_name: &str, route_args: bool) {
    let mut config = serde_json::json!({ "query_id": trips.query_id, "items": 10 });
    if route_args {
        config["route_args"] = serde_json::Value::Bool(true);
    }
    let tile = app
        .state
        .tiles()
        .create(CreateTile {
            machine_name: machine_name.to_string(),
            label: "Trips this month".to_string(),
            region: Some("sidebar".to_string()),
            tile_type: Some("gather_query".to_string()),
            config: Some(config),
            visibility: Some(serde_json::json!({
                "paths": [
                    format!("{}/*", trips.prefix),
                    format!("/gather/{}", trips.query_id),
                ]
            })),
            weight: Some(0),
            status: Some(1),
            plugin: None,
            stage_id: Some(LIVE_STAGE_ID),
        })
        .await
        .expect("create tile");
    let state = app.state.clone();
    defer_cleanup(move || async move {
        let _ = state.tiles().delete(tile.id).await;
    });
}

/// A tile set to take route arguments lists the month of the month page it is
/// on; the same tile on a page that is no gather route, and a tile not set to
/// take them anywhere, list every row as before.
#[test]
fn a_gather_tile_takes_the_route_arguments_when_set_to() {
    run_test(async {
        let app = app();
        let trips = trips(app).await;
        let stamp = unique();
        let taking = format!("b415_month_{stamp}");
        let plain = format!("b415_plain_{stamp}");
        trips_tile(app, &trips, &taking, true).await;
        trips_tile(app, &trips, &plain, false).await;

        let may = format!("{}/2031/05", trips.prefix);
        let (status, html) = get(app, &may).await;
        assert_eq!(status, StatusCode::OK, "{may}");
        assert_eq!(
            listed(tile_html(&html, &taking), &trips.tag),
            vec!["Lisbon", "Porto"],
            "on {may} the tile taking route arguments lists May's trips only"
        );
        assert_eq!(
            listed(tile_html(&html, &plain), &trips.tag),
            vec!["Lisbon", "Porto", "Rome"],
            "a tile not set to take them lists every trip, as before"
        );

        let june = format!("{}/2031/06", trips.prefix);
        let (_, html) = get(app, &june).await;
        assert_eq!(
            listed(tile_html(&html, &taking), &trips.tag),
            vec!["Rome"],
            "on {june} it lists June's"
        );

        // The gather's own page is no gather route: no route arguments, so
        // the tile lists every trip, as it always did.
        let own = format!("/gather/{}", trips.query_id);
        let (status, html) = get(app, &own).await;
        assert_eq!(status, StatusCode::OK, "{own}");
        assert_eq!(
            listed(tile_html(&html, &taking), &trips.tag),
            vec!["Lisbon", "Porto", "Rome"],
            "on {own} the tile lists every trip"
        );
    });
}

/// POST the add-tile form for a `gather_query` tile `machine_name`, with the
/// route arguments box ticked or not; the tile is removed when the test ends.
async fn add_gather_tile(app: &TestApp, cookies: &str, machine_name: &str, route_args: bool) {
    let pool = app.db.clone();
    let name = machine_name.to_string();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM tile WHERE machine_name = $1")
            .bind(name)
            .execute(&pool)
            .await;
    });
    let (status, html) = get_as(app, "/admin/structure/tiles/add", Some(cookies)).await;
    assert_eq!(status, StatusCode::OK, "the add-tile form");
    let mut body = vec![common::form_fields(&html, "tile_form")];
    let mut fields = vec![
        ("machine_name", machine_name),
        ("label", "Month tile"),
        ("region", "sidebar"),
        ("tile_type", "gather_query"),
        ("query_id", "b415_form_gather"),
        ("items", "5"),
        ("weight", "0"),
    ];
    if route_args {
        fields.push(("route_args", "1"));
    }
    body.extend(
        fields
            .iter()
            .map(|(k, v)| format!("{k}={}", urlencoding::encode(v))),
    );
    let response = app
        .request_with_cookies(
            Request::post("/admin/structure/tiles/add")
                .header("content-type", "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::from(body.join("&")))
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::SEE_OTHER,
        "{machine_name} saved"
    );
}

/// The tile form offers the setting, stores it only when ticked, and shows it
/// again on the edit form.
#[test]
fn the_tile_form_stores_route_args_only_when_ticked() {
    run_test(async {
        let app = app();
        let stamp = unique();
        let name = format!("b415adm_{stamp}");
        app.create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let pool = app.db.clone();
        let user = name.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(user)
                .execute(&pool)
                .await;
        });
        let cookies = app.login(&name, "test-password-123").await;

        let ticked = format!("b415_form_on_{stamp}");
        let unticked = format!("b415_form_off_{stamp}");
        add_gather_tile(app, &cookies, &ticked, true).await;
        add_gather_tile(app, &cookies, &unticked, false).await;

        let config = |machine_name: String| async move {
            sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT config FROM tile WHERE machine_name = $1",
            )
            .bind(machine_name)
            .fetch_one(&app.db)
            .await
            .expect("tile saved")
        };
        let on = config(ticked.clone()).await;
        assert_eq!(on["route_args"], serde_json::json!(true), "{on}");
        let off = config(unticked).await;
        assert!(
            off.get("route_args").is_none(),
            "an unticked box stores nothing: {off}"
        );

        let id: Uuid = sqlx::query_scalar("SELECT id FROM tile WHERE machine_name = $1")
            .bind(&ticked)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let (_, html) = get_as(
            app,
            &format!("/admin/structure/tiles/{id}/edit"),
            Some(&cookies),
        )
        .await;
        let field = &html[html.find("name=\"route_args\"").expect("a route_args box")..];
        let field = &field[..field.find('>').unwrap()];
        assert!(
            field.contains("checked"),
            "the box is ticked again: {field}"
        );
    });
}

/// Sign in a viewer who may use stages and switch it to a fresh internal
/// stage; the stage, its aliases and the user are removed when the test ends.
async fn staged_viewer(app: &TestApp) -> (Uuid, String) {
    let stage = common::create_test_stage(app, "b415a").await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM url_alias WHERE stage_id = $1",
            "DELETE FROM stage_config WHERE tag_id = $1",
            "DELETE FROM category_tag WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(stage).execute(&pool).await;
        }
    });
    let (user, cookies) =
        common::user_holding(app, "b415stage", &["access content", "use stages"]).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user)
            .execute(&pool)
            .await;
    });
    let token = csrf(app, &cookies).await;
    let switched = app
        .request_with_cookies(
            Request::post("/admin/stage/switch")
                .header("content-type", "application/json")
                .header("x-forwarded-for", common::test_ip_for(&cookies))
                .header("x-csrf-token", token)
                .body(Body::from(
                    serde_json::json!({ "stage_id": stage.to_string() }).to_string(),
                ))
                .unwrap(),
            &cookies,
        )
        .await
        .status();
    assert!(switched.is_success(), "switch to the stage: {switched}");
    (stage, cookies)
}

/// An alias on the viewer's stage in a language the request is not read in
/// does not win, and does not hide the Live alias at the same path that may.
#[test]
fn an_ineligible_stage_alias_does_not_hide_a_live_one() {
    run_test(async {
        let app = app();
        let trips = trips(app).await;
        let stamp = unique();
        let (stage, cookies) = staged_viewer(app).await;

        let path = format!("{}/both-2029", trips.prefix);
        let italian = format!("Staged Italian trip {stamp}");
        let italian_item = page(app, &italian).await;
        alias(app, italian_item, &path, "it", stage).await;
        let english = format!("Live English trip {stamp}");
        let english_item = page(app, &english).await;
        alias(app, english_item, &path, "en", LIVE_STAGE_ID).await;

        let (status, html) = get_as(app, &path, Some(&cookies)).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(
            html.contains(&english) && !html.contains(&italian),
            "{path} in English on the stage serves the Live English alias"
        );
    });
}

/// The lookup an alias must pass to win over a gather route returns only an
/// alias in the languages it is given, preferring the first: an alias in
/// another language, however recent, does not stand in front of one, as it
/// would for a site whose default language is not English.
#[test]
fn the_exact_alias_lookup_keeps_to_its_languages() {
    run_test(async {
        let app = app();
        let stamp = unique();
        let path = format!("/b415-lang-{stamp}");
        let hebrew = page(app, &format!("Hebrew page {stamp}")).await;
        alias(app, hebrew, &path, "he", LIVE_STAGE_ID).await;
        let english = page(app, &format!("English page {stamp}")).await;
        alias(app, english, &path, "en", LIVE_STAGE_ID).await;

        // Read in Italian on a site whose default is Hebrew: the newer English
        // alias is in neither language.
        let found =
            UrlAlias::resolve_exact_in(&app.db, &[&path], LIVE_STAGE_ID, "it", &["it", "he"])
                .await
                .expect("lookup")
                .expect("the Hebrew alias");
        assert_eq!(found.alias.source, format!("/item/{hebrew}"));
        assert!(found.exact);

        // Neither language: nothing, although two aliases are at the path.
        let none = UrlAlias::resolve_exact_in(&app.db, &[&path], LIVE_STAGE_ID, "it", &["it"])
            .await
            .expect("lookup");
        assert!(none.is_none());
    });
}
