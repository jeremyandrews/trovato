#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Who is shown a field of somebody's profile (BG11 part 14): everybody who may
//! read the profile, the members of the site, or the person and who administers
//! accounts alone, as the site set it for the field (`settings.visibility`).
//!
//! Each site here is a test's own, with a field of each visibility
//! (`common/profile_site.rs`). What a gather says of a field by its rows, their
//! order and its options is in `profile_fields_gather_test`, the form a person
//! fills in in `profile_form_test`, and the setting's screen and files in
//! `profile_fields_admin_test`.
//!
//! Requires Postgres and Redis, and the plugins of `scripts/ci-build-plugins.sh`.

mod common;
#[path = "common/profile_site.rs"]
mod profile_site;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{defer_cleanup, run_test};
use profile_site::{ALL, DIARY, PHONE, Person, ProfileSite, TOWN, manager, member, said, visitor};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

/// A gather of the profiles of `people`, gone when the test ends.
async fn listing(site: &ProfileSite, people: &[&Person], filter: Option<Value>) -> String {
    let id = format!("bg11p14f_{}", &Uuid::now_v7().simple().to_string()[16..]);
    let ids: Vec<Uuid> = people.iter().map(|p| p.id).collect();
    let mut filters = vec![json!({ "field": "author_id", "operator": "in", "value": ids })];
    filters.extend(filter);
    let query = serde_json::from_value(json!({
        "query_id": id, "label": "Profiles", "description": null, "plugin": "core",
        "created": 0, "changed": 0,
        "definition": { "base_table": "item", "kinds": ["profile"], "filters": filters,
            "sorts": [{ "field": "created", "direction": "desc" }] },
        "display": { "items_per_page": 50 },
    }))
    .expect("a gather");
    let gather = site.app.state.gather();
    site.within(gather.register_query(query)).await.unwrap();
    let (db, owned) = (site.app.db.clone(), id.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
            .bind(owned)
            .execute(&db)
            .await;
    });
    id
}

/// A field that says it refers to profiles suggests none: a profile has no title to be
/// found by, and whether there is one is not told.
#[test]
fn no_profile_is_suggested_to_a_field_that_refers_to_items() {
    run_test(async {
        let site = ProfileSite::new("pdsuggest").await;
        let ada = site.person("pdsuggest").await;
        site.add_field("field_friend", "public").await;
        let friend = json!({ "field_type": { "RecordReference": "profile" } });
        site.redefine("field_friend", friend).await;
        let boss = site.owner().await;
        let title: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(ada.profile)
            .fetch_one(&site.app.db)
            .await
            .unwrap();
        for (who, cookies) in [
            ("a visitor", ""),
            ("Ada", &ada.cookies),
            ("the owner", &boss.cookies),
        ] {
            for asked in [title.as_str(), ada.name.as_str(), TOWN] {
                for field in ["", "&item_type=profile&field=field_friend"] {
                    let path = format!(
                        "/api/v1/items/autocomplete?type=profile&q={}{field}",
                        urlencoding::encode(asked)
                    );
                    let (status, _, body) = site.get(cookies, &path).await;
                    assert_eq!(status, StatusCode::OK, "{who}: {body}");
                    let found: Value = serde_json::from_str(&body).unwrap();
                    assert_eq!(found["data"], json!([]), "{who}: {asked}{field}");
                    assert_eq!(found["total"], json!(0), "{who}: {asked}{field}");
                }
            }
        }
    });
}

/// A file named in the text of a profile opens for whoever added it and for who manages
/// media, and for nobody else, whoever sees the text: what `docs/admin/field-rules.md`
/// says of it, until files have a rule for profiles.
#[test]
fn a_file_in_the_text_of_a_profile_opens_by_the_rule_of_files_alone() {
    run_test(async {
        let site = ProfileSite::new("pfembed").await;
        let ada = site.person("pf_ada").await;
        let bert = site.newcomer("pf_bert").await;
        let owner = site.owner().await;
        let files = site.app.state.files();
        let kept = files.upload(ada.id, "run.txt", "text/plain", b"a run");
        let kept = site.within(kept).await.expect("a file of hers");
        let at = format!("/files/{}", kept.uri.strip_prefix("local://").unwrap());
        site.tell(&ada, json!({ "field_town": at })).await;
        for who_sees in ["public", "private"] {
            site.show_to("field_town", json!(who_sees)).await.unwrap();
            for (who, cookies, opens) in [
                ("the person", ada.cookies.as_str(), true),
                ("who manages media", owner.cookies.as_str(), true),
                ("a member", bert.cookies.as_str(), false),
                ("a visitor", "", false),
            ] {
                let (status, _, _) = site.get(cookies, &at).await;
                let expected = match opens {
                    true => StatusCode::OK,
                    false => StatusCode::NOT_FOUND,
                };
                assert_eq!(status, expected, "{who}, {who_sees}");
            }
        }
    });
}

/// The person's page by its two addresses, the JSON of a listing and the listing's
/// own page, for each sort of viewer.
#[test]
fn a_field_is_shown_to_whom_its_visibility_names() {
    run_test(async {
        let site = ProfileSite::new("pfwho").await;
        let ada = site.person("pf_ada").await;
        let bert = site.newcomer("pf_bert").await;
        let owner = site.owner().await;
        let listed = listing(&site, &[&ada], None).await;
        for (who, cookies, sees) in [
            ("the person", ada.cookies.as_str(), &ALL[..]),
            ("another member", bert.cookies.as_str(), &[TOWN, PHONE][..]),
            ("a visitor", "", &[TOWN][..]),
            ("who administers the site", owner.cookies.as_str(), &ALL[..]),
        ] {
            for path in [
                format!("/user/{}", ada.id),
                format!("/users/{}", ada.name),
                format!("/api/v1/query/{listed}/execute"),
            ] {
                let (status, _, body) = site.get(cookies, &path).await;
                assert_eq!(status, StatusCode::OK, "{who}: {path}");
                assert_eq!(said(&body), sees, "{who}: {path}: {body}");
            }
            let (_, _, page) = site.get(cookies, &format!("/gather/{listed}")).await;
            for value in ALL {
                assert!(
                    sees.contains(&value) || !page.contains(value),
                    "{who}: {value} on the listing's page"
                );
            }
        }
    });
}

/// A feed draws each entry from its whole item, whatever the gather lists: of a profile
/// it has those of the fields a lens of the site's names that its reader is shown, those
/// that say how the person is told of things among them.
#[test]
fn a_feed_of_profiles_has_the_fields_its_reader_is_shown() {
    use trovato_kernel::display::store;
    use trovato_kernel::routes::feed::build_feed_router;
    run_test(async {
        let site = ProfileSite::new("pffeed").await;
        let ada = site.person("pf_ada").await;
        site.tell(&ada, json!({ "digest_frequency": "weekly" }))
            .await;
        let bert = site.newcomer("pf_bert").await;
        let owner = site.owner().await;
        let listed = listing(&site, &[&ada], None).await;
        let gather = site.app.state.gather();
        let mut query = site
            .within(async { gather.get_query(&listed) })
            .await
            .expect("the listing");
        let path = format!("/rss/{listed}.xml");
        query.definition.fields =
            serde_json::from_value(json!([{ "field_name": "id" }, { "field_name": "title" }]))
                .unwrap();
        query.display.feed =
            Some(serde_json::from_value(json!({ "path": path, "title": "People" })).unwrap());
        site.within(gather.register_query(query.clone()))
            .await
            .unwrap();
        let sessions = trovato_kernel::session::create_session_layer(
            &trovato_test_utils::env::redis_url(),
            tower_sessions::cookie::SameSite::Strict,
            trovato_kernel::session::CookieSecure::Always,
        )
        .await
        .unwrap();
        let of_type = site
            .within(async { site.app.state.content_types().get("profile") })
            .await
            .unwrap();
        for own_lens in [false, true] {
            if own_lens {
                let lens = [
                    "field_diary",
                    "digest_frequency",
                    "field_phone",
                    "field_town",
                ]
                .map(|name| json!({ "field": name }));
                let lens = serde_json::from_value(json!({ "fields": lens })).unwrap();
                let saved = store::save(&site.app.db, "profile", "feed", &lens, &of_type.fields);
                site.within(saved).await.unwrap().expect("the site's lens");
            }
            for (who, cookies, sees) in [
                ("the person", ada.cookies.as_str(), &ALL[..]),
                ("another member", bert.cookies.as_str(), &[TOWN, PHONE][..]),
                ("a visitor", "", &[TOWN][..]),
                ("who administers the site", owner.cookies.as_str(), &ALL[..]),
            ] {
                for path in [path.clone(), format!("/rss/{listed}.atom")] {
                    let request = Request::get(&path)
                        .header(header::HOST, &site.site.host)
                        .header(header::COOKIE, cookies)
                        .body(Body::empty())
                        .unwrap();
                    let feed = build_feed_router(std::slice::from_ref(&query))
                        .with_state(site.app.state.clone())
                        .layer(sessions.clone());
                    let answer = site.within(feed.oneshot(request)).await.unwrap();
                    assert_eq!(answer.status(), StatusCode::OK, "{who}: {path}");
                    let feed = body_of(answer).await;
                    let what = format!("{who}, a lens of the site's: {own_lens}: {feed}");
                    assert!(
                        feed.contains(&ada.id.to_string()) || feed.contains(&ada.name),
                        "{what}"
                    );
                    // The lens as shipped draws the text of an item, which a profile has not.
                    assert_eq!(said(&feed), if own_lens { sees } else { &[] }, "{what}");
                    let all = own_lens && sees.len() == ALL.len();
                    assert_eq!(feed.contains("Weekly"), all, "{what}");
                }
            }
        }
    });
}

/// The item of a profile answers by its own address with nothing of the fields.
#[test]
fn a_profiles_other_addresses_say_nothing() {
    run_test(async {
        let site = ProfileSite::new("pfaddr").await;
        let ada = site.person("pf_addr").await;
        let bert = site.newcomer("pf_addr").await;
        for path in [
            format!("/item/{}", ada.profile),
            format!("/api/v1/items/{}", ada.profile),
            format!("/api/v1/items/{}/edit", ada.profile),
            format!("/item/{}/edit", ada.profile),
            format!("/item/{}/revisions", ada.profile),
            format!("/search?q={TOWN}"),
            format!("/api/v1/search?q={TOWN}"),
            format!("/search?q={DIARY}"),
            "/user/data-export".to_string(),
        ] {
            for cookies in ["", bert.cookies.as_str()] {
                let (_, _, body) = site.get(cookies, &path).await;
                // The search page repeats the words asked for, and finds nobody.
                assert!(!body.contains(PHONE), "{path}");
                assert!(!body.contains(&ada.id.to_string()), "{path}: {body}");
                if !path.contains("q=") {
                    assert_eq!(said(&body), [""; 0], "{path}");
                }
            }
        }
    });
}

/// A visitor who may not read profiles is shown none, whatever its fields say.
#[test]
fn an_open_field_opens_no_profile() {
    run_test(async {
        let site = ProfileSite::shut("pfshut").await;
        let ada = site.person("pf_shut").await;
        let bert = site.newcomer("pf_shut").await;
        let listed = listing(&site, &[&ada], None).await;
        for cookies in ["", bert.cookies.as_str()] {
            for path in [
                format!("/user/{}", ada.id),
                format!("/api/v1/query/{listed}/execute"),
            ] {
                let (_, _, body) = site.get(cookies, &path).await;
                assert_eq!(said(&body), [""; 0], "{path}");
            }
        }
    });
}

/// A blocked person's page is their own and an administrator's.
#[test]
fn a_blocked_persons_open_field_is_shown_to_nobody_else() {
    run_test(async {
        let site = ProfileSite::new("pfblock").await;
        let ada = site.person("pf_block").await;
        let listed = listing(&site, &[&ada], None).await;
        for path in [
            format!("/user/{}", ada.id),
            format!("/api/v1/query/{listed}/execute"),
        ] {
            let (_, _, body) = site.get("", &path).await;
            assert_eq!(said(&body), [TOWN], "{path}");
        }
        let block = trovato_kernel::models::UpdateUser {
            status: Some(0),
            ..Default::default()
        };
        let users = site.app.state.users();
        site.within(users.update(ada.id, block, &ada.context()))
            .await
            .unwrap();
        for path in [
            format!("/user/{}", ada.id),
            format!("/api/v1/query/{listed}/execute"),
        ] {
            let (_, _, body) = site.get("", &path).await;
            assert_eq!(said(&body), [""; 0], "{path}");
        }
    });
}

/// The same answers through the tools, over the JSON API and over MCP.
#[test]
fn a_tool_answers_with_the_fields_its_caller_is_shown() {
    run_test(async {
        let site = ProfileSite::new("pftool").await;
        let ada = site.person("pf_tool").await;
        let bert = site.newcomer("pf_tool").await;
        let all = listing(&site, &[&ada], None).await;
        let by = |field: &str, value: &str| {
            Some(
                json!({ "field": format!("fields.{field}"), "operator": "equals",
                "value": value }),
            )
        };
        let by_diary = listing(&site, &[&ada], by("field_diary", DIARY)).await;
        let by_phone = listing(&site, &[&ada], by("field_phone", PHONE)).await;
        for (person, sees) in [(&bert, &[TOWN, PHONE][..]), (&ada, &ALL[..])] {
            let raw = common::tool_token(site.app, person.id).await;
            let own = person.id == ada.id;
            for (query, rows) in [(&all, 1), (&by_phone, 1), (&by_diary, i64::from(own))] {
                let input = json!({ "query_id": query });
                let request = Request::post("/api/v1/tools/gather_run")
                    .header(header::HOST, &site.site.host)
                    .header(header::AUTHORIZATION, format!("Bearer {raw}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(input.to_string()))
                    .unwrap();
                let answer = body_of(site.app.request(request).await).await;
                let said_all = if rows == 0 { &[][..] } else { sees };
                assert_eq!(said(&answer), said_all, "{query}: {answer}");
                let found: Value = serde_json::from_str(&answer).unwrap();
                let total = found
                    .pointer("/result/total")
                    .or_else(|| found.pointer("/data/total"))
                    .or_else(|| found.get("total"));
                assert_eq!(total, Some(&json!(rows)), "{answer}");
                let told = mcp(&site, &raw, "gather_run", input).await;
                assert_eq!(said(&told), said_all, "MCP, {query}: {told}");
            }
        }
    });
}

async fn body_of(response: axum::response::Response) -> String {
    let body = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

/// Call `tool` over the site's `/mcp`: everything the server says of it.
async fn mcp(site: &ProfileSite, raw: &str, tool: &str, input: Value) -> String {
    let mut session: Option<String> = None;
    let mut last = String::new();
    for (step, message) in [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "profile-fields-test", "version": "1" } } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": tool, "arguments": input } }),
    ]
    .into_iter()
    .enumerate()
    {
        let mut request = Request::post("/mcp")
            .header(header::HOST, &site.site.host)
            .header(header::AUTHORIZATION, format!("Bearer {raw}"))
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(id) = &session {
            request = request.header("mcp-session-id", id);
        }
        let response = site
            .app
            .request(request.body(Body::from(message.to_string())).unwrap())
            .await;
        assert!(response.status().is_success(), "step {step}: {response:?}");
        if let Some(id) = response.headers().get("mcp-session-id") {
            session = Some(id.to_str().unwrap().to_string());
        }
        last = body_of(response).await;
    }
    assert!(last.contains("result"), "an answer to the call: {last}");
    last
}

/// A field nobody set, one set to a word the kernel does not know and a value the
/// type has no field for are as private as one set to `private`.
#[test]
fn what_no_visibility_opens_is_private() {
    run_test(async {
        let site = ProfileSite::plain("pfunset").await;
        let types = site.app.state.content_types();
        for name in ["field_unset", "field_odd", "field_null", "field_town"] {
            site.within(types.add_field("profile", name, name, "text"))
                .await
                .unwrap();
        }
        site.show_to("field_town", json!("public")).await.unwrap();
        // As a row written past the check would have it.
        sqlx::query(
            "UPDATE site_item_type SET settings = jsonb_set(settings, '{fields}', ( \
               SELECT jsonb_agg(CASE f->>'field_name' \
                 WHEN 'field_odd' THEN jsonb_set(f, '{settings}', '{\"visibility\": \"Public\"}') \
                 WHEN 'field_null' THEN jsonb_set(f, '{settings}', '{\"visibility\": null}') \
                 ELSE f END) FROM jsonb_array_elements(settings->'fields') f)) \
             WHERE tenant_id = $1 AND type = 'profile'",
        )
        .bind(site.site.tenant)
        .execute(&site.app.db)
        .await
        .unwrap();
        site.within(types.reload_site(site.site.tenant))
            .await
            .unwrap();
        let ada = site.newcomer("pf_unset").await;
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(ada.profile)
            .bind(
                json!({ "field_unset": "u", "field_odd": "o", "field_null": "n",
                "field_gone": "g", "field_town": TOWN }),
            )
            .execute(&site.app.db)
            .await
            .unwrap();
        let items = site.app.state.items();
        for (who, viewer) in [("a member", member()), ("a visitor", visitor())] {
            let (item, _) = site
                .within(items.load_for_view(ada.profile, &viewer))
                .await
                .unwrap()
                .expect("they may read the profile");
            assert_eq!(item.fields, json!({ "field_town": TOWN }), "{who}");
        }
    });
}

/// A plugin that decides on fields takes a field away that the site opened, and
/// what it allows opens nothing the site keeps private.
#[test]
fn a_plugin_only_narrows_what_a_visibility_gives() {
    run_test(async {
        let site = ProfileSite::new("pfplug").await;
        let ada = site.person("pf_plug").await;
        let rules = json!({ "role_rules": { "profile": {
            "field_town": "nobody holds this", "field_diary": "access content" } } });
        let key = "plugin.trovato_field_access_ref.field_rules";
        site.within(trovato_kernel::models::SiteConfig::set(
            &site.app.db,
            key,
            json!(rules.to_string()),
        ))
        .await
        .unwrap();
        let items = common::item_service_with_ref_plugin(site.app.db.clone());
        items.set_content_types((**site.app.state.content_types()).clone());
        let names: Vec<String> = ["field_town", "field_phone", "field_diary"]
            .map(String::from)
            .to_vec();
        for (who, viewer, sees) in [
            ("a member", member(), &[PHONE][..]),
            ("a visitor", visitor(), &[][..]),
        ] {
            let decided = site
                .within(items.field_access_decisions(&viewer, "profile", &names, "view"))
                .await;
            assert!(!decided["field_town"], "{who}: the plugin denies it");
            assert!(!decided["field_diary"], "{who}: the plugin allows it");
            let (item, _) = site
                .within(items.load_for_view(ada.profile, &viewer))
                .await
                .unwrap()
                .expect("they may read the profile");
            assert_eq!(said(&item.fields.to_string()), sees, "{who}");
        }
        // A field the site limits needs its permission besides.
        let types = site.app.state.content_types();
        let limits = json!({ "view": true });
        site.within(types.set_field_setting("profile", "field_phone", "access", limits))
            .await
            .unwrap();
        let (item, _) = site
            .within(site.app.state.items().load_for_view(ada.profile, &member()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(said(&item.fields.to_string()), [TOWN], "the limit holds");
    });
}

/// The words of a profile in another language are as visible as the field they
/// are of, on the page, by themselves and in the list of an item's translations.
#[test]
fn a_translation_of_a_profile_shows_the_fields_the_profile_does() {
    run_test(async {
        let site = ProfileSite::new("pfword").await;
        let ada = site.person("pf_word").await;
        let fields = json!({ "field_town": "Zuidlaren, IT", "field_phone": "555-0147-88 IT",
            "field_diary": "wrote-this-for-myself IT" });
        let words = common::translate(&site.app.db, ada.profile, "it", "Profilo", fields).await;
        let items = site.app.state.items();
        for (who, viewer, sees) in [
            ("a member", member(), &[TOWN, PHONE][..]),
            ("a visitor", visitor(), &[TOWN][..]),
            ("the person", ada.context(), &ALL[..]),
            ("who administers accounts", manager(), &ALL[..]),
        ] {
            let translation = site.within(items.load(words)).await.unwrap().unwrap();
            let names: Vec<String> = ["field_town", "field_phone", "field_diary"]
                .map(String::from)
                .to_vec();
            let open = site
                .within(items.accessible_fields_of(&viewer, &translation, &names, "view"))
                .await;
            assert_eq!(open.len(), sees.len(), "{who}: {open:?}");
            let page = json!({ "base_table": "item", "kinds": ["translation"],
                "filters": [{ "field": "id", "operator": "equals", "value": words }] });
            let context = trovato_kernel::gather::QueryContext {
                current_user_id: Some(viewer.id),
                viewer: Some(viewer.clone()),
                ..Default::default()
            };
            let rows = site
                .within(site.app.state.gather().execute_definition(
                    &serde_json::from_value(page).unwrap(),
                    &serde_json::from_value(json!({ "items_per_page": 5 })).unwrap(),
                    1,
                    Default::default(),
                    trovato_kernel::models::stage::LIVE_STAGE_ID,
                    &context,
                ))
                .await
                .unwrap();
            let told = json!(rows.items).to_string();
            assert_eq!(said(&told), sees, "{who}: {told}");
        }
    });
}

/// The person's archive holds every field of their profile, and nobody else's
/// archive holds one.
#[test]
fn an_archive_holds_the_whole_profile_of_its_person() {
    run_test(async {
        let site = ProfileSite::new("pfzip").await;
        let ada = site.person("pf_zip").await;
        let bert = site.newcomer("pf_zip").await;
        for (person, sees) in [(&ada, &ALL[..]), (&bert, &[][..])] {
            let (status, _, body) = site.get(&person.cookies, "/user/data-export.json").await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(said(&body), sees, "{}", person.name);
        }
    });
}
