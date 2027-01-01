#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B663 for the profiles of people (BG11 part 14): while an enabled plugin that guards
//! fields is missing or fails to answer, no field a site added to its profiles leaves
//! it, whatever its visibility, and no list is steered by one. What a person still saves
//! is asked by `field_guard_profile_form_test`. `field_guard_paths_test` asks the same of
//! other items, and its export test has a profile too.
//!
//! The control of each path is the same site with the plugin whole. Requires Postgres,
//! Redis and the plugins of `scripts/ci-build-plugins.sh`.

mod common;
#[path = "field_guard_site/mod.rs"]
mod field_guard_site;
#[path = "field_guard_site/profiles.rs"]
mod guarded_profiles;

use axum::body::Body;
use axum::http::{Request, header};
use common::{TestApp, run_test};
use field_guard_site::{OPEN, PRIVATE, SECRET, Site, break_guard, holds_no_field, page, visitor};
use guarded_profiles::{
    Guard, TOWN, guard_is, guard_traps_at_z, person, profile_site, profile_site_on,
};
use serde_json::{Value, json};
use uuid::Uuid;

/// A gather of the profiles of `people`, with `more` in its definition.
async fn people(app: &TestApp, id: &str, people: &[Uuid], more: Value) {
    let mut filters = vec![json!({ "field": "author_id", "operator": "in", "value": people })];
    let mut more = more;
    if let Some(own) = more.as_object_mut().unwrap().remove("filters") {
        filters.extend(own.as_array().unwrap().iter().cloned());
    }
    let mut definition = json!({
        "base_table": "item", "kinds": ["profile"], "filters": filters,
        "fields": [
            { "field_name": "id" },
            { "field_name": format!("fields.{TOWN}"), "label": "Town" },
            { "field_name": format!("fields.{PRIVATE}"), "label": "Private" },
            { "field_name": "fields" },
        ],
    });
    for (key, value) in more.as_object().unwrap() {
        definition[key] = value.clone();
    }
    let query = serde_json::from_value(json!({
        "query_id": id, "label": id, "definition": definition, "plugin": "core",
        "display": { "items_per_page": 10 }, "created": 0, "changed": 0,
    }))
    .unwrap();
    app.state.gather().register_query(query).await.unwrap();
}

/// What the tool `gather_run` answers `who` about the gather `query`.
async fn tool_says(app: &TestApp, who: Uuid, query: &str) -> String {
    let raw = common::tool_token(app, who).await;
    let request = Request::post("/api/v1/tools/gather_run")
        .header(header::AUTHORIZATION, format!("Bearer {raw}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "query_id": query }).to_string()))
        .unwrap();
    let answer = app.request(request).await;
    assert_eq!(answer.status(), 200, "{query}");
    let said = axum::body::to_bytes(answer.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8_lossy(&said).into_owned()
}

/// The site's own fields of a profile, whatever their visibility: on the person's page,
/// in lists, to a tool, and in a translation, to a visitor, a member,
/// who administers accounts and the person. No cache keeps what was shown meanwhile.
#[test]
fn no_path_gives_a_field_of_a_profile() {
    run_test(async {
        let (site, mut app) = profile_site("b663_profile").await;
        let (ada, profile, name, own) = person(&app, "guarded_ada").await;
        let (_, member) = common::user_holding(&app, "guarded_m", &[]).await;
        let (bert, manager) =
            common::user_holding(&app, "guarded_b", &["administer users", "use tool api"]).await;
        let (_, administrator) = common::owned_login(&app, "guarded_a", true).await;
        people(&app, "guarded_people", &[ada], json!({})).await;
        let words = json!({ TOWN: format!("{OPEN} IT"), PRIVATE: SECRET });
        let words = common::translate(&app.db, profile, "it", "Profilo", words).await;

        for guard in [Guard::Whole, Guard::Traps, Guard::Whole, Guard::Missing] {
            app = Box::pin(guard_is(&site, app, guard)).await;
            let mut read = Vec::new();
            for (who, cookies) in [
                ("a visitor", ""),
                ("a member", &member),
                ("who administers accounts", &manager),
                ("the person", &own),
            ] {
                for path in [
                    format!("/user/{ada}"),
                    format!("/users/{name}"),
                    "/gather/guarded_people".to_string(),
                    "/api/v1/query/guarded_people/execute".to_string(),
                ] {
                    let text = page(&app, &path, cookies).await;
                    read.push((format!("{who}: {path}"), text));
                }
            }
            for (who, id) in [("the person's tool", ada), ("a tool", bert)] {
                read.push((who.to_string(), tool_says(&app, id, "guarded_people").await));
            }
            let mut herself = field_guard_site::member();
            herself.id = ada;
            let names = [TOWN.to_string(), PRIVATE.to_string()];
            for (who, viewer) in [("a visitor", visitor()), ("the person", herself)] {
                let items = app.state.items();
                let item = items.load(words).await.unwrap().unwrap();
                let open = items
                    .accessible_fields_of(&viewer, &item, &names, "view")
                    .await;
                let shown: Vec<_> = open.iter().map(|n| item.fields[n].to_string()).collect();
                read.push((format!("{who}: the translation"), shown.join(" ")));
            }
            for (what, text) in read {
                let what = format!("{guard:?}, {what}");
                if guard == Guard::Whole {
                    assert!(!text.contains(SECRET), "{what}: the guard's own field");
                    assert!(text.contains(OPEN), "{what}: the control: {text}");
                } else {
                    holds_no_field(&what, &text);
                }
            }
            for path in [format!("/user/{ada}"), "/gather/guarded_people".to_string()] {
                let text = page(&app, &path, &administrator).await;
                assert!(text.contains(OPEN), "{guard:?}, an administrator: {path}");
            }
        }
    });
}

/// Neither which profiles a gather lists, nor their order, their number or what its
/// filters offer tells what a hidden field holds, the person's own list neither.
#[test]
fn no_gather_of_profiles_is_steered_by_a_hidden_field() {
    run_test(async {
        let (site, mut app) = profile_site("b663_steer").await;
        let (ada, first, _, own) = person(&app, "steer_a").await;
        let (bert, second, _, _) = person(&app, "steer_b").await;
        let (_, manager) = common::user_holding(&app, "steer_m", &["administer users"]).await;
        for (profile, town) in [(first, "Aaltenquokka"), (second, "Zwollequokka")] {
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(profile)
                .bind(json!({ TOWN: town }))
                .execute(&app.db)
                .await
                .unwrap();
        }
        let both = [ada, bert];
        let field = format!("fields.{TOWN}");
        let exposed = json!({ "field": field, "operator": "equals", "value": "",
            "exposed": true, "exposed_label": "Town" });
        let mut offered = exposed.clone();
        offered["widget"] = json!({ "type": "dynamic_options", "source_field": field });
        let fixed = json!({ "field": field, "operator": "equals", "value": "Aaltenquokka" });
        people(&app, "by_town", &both, json!({ "filters": [exposed] })).await;
        people(
            &app,
            "of_a_town",
            &both,
            json!({ "filters": [fixed.clone()] }),
        )
        .await;
        people(&app, "offers", &both, json!({ "filters": [offered] })).await;
        // Beside other items, where no one type is asked about.
        let mixed = json!({ "kinds": ["content", "profile"], "filters": [exposed] });
        people(&app, "mixed_by_town", &both, mixed).await;
        let mixed = json!({ "kinds": ["content", "profile"], "filters": [fixed] });
        people(&app, "mixed_of_a_town", &both, mixed).await;
        for direction in ["asc", "desc"] {
            let sorts = json!({ "sorts": [{ "field": field, "direction": direction }] });
            people(&app, &format!("town_{direction}"), &both, sorts).await;
        }
        // Who is listed, in order, and the total.
        let list = async |app: &TestApp, cookies: &str, path: &str| -> (Vec<String>, Value) {
            let text = page(app, &format!("/api/v1/query/{path}"), cookies).await;
            let answer: Value = serde_json::from_str(&text).unwrap();
            let rows = answer["data"].as_array();
            let rows = rows.unwrap_or_else(|| panic!("no rows: {text}")).iter();
            let ids = rows.map(|row| row["id"].as_str().unwrap().to_string());
            (ids.collect(), answer["total"].clone())
        };
        for guard in [Guard::Whole, Guard::Traps, Guard::Missing] {
            app = Box::pin(guard_is(&site, app, guard)).await;
            let whole = guard == Guard::Whole;
            for (who, cookies) in [
                ("a visitor", ""),
                ("the person", own.as_str()),
                ("who administers accounts", manager.as_str()),
            ] {
                let what = format!("{guard:?}, {who}");
                for by in ["by_town", "mixed_by_town"] {
                    let of = async |town: &str| {
                        let path = format!("{by}/execute?{field}={town}");
                        list(&app, cookies, &path).await
                    };
                    let (hers, his) = (of("Aaltenquokka").await, of("Zwollequokka").await);
                    let nobodys = of("Quokkatown").await;
                    let same = hers == his && hers == nobodys;
                    assert_eq!(same, !whole, "{what}: {by}: {hers:?} {his:?} {nobodys:?}");
                }
                for of in ["of_a_town", "mixed_of_a_town"] {
                    let (rows, total) = list(&app, cookies, &format!("{of}/execute")).await;
                    let expected = usize::from(whole);
                    assert_eq!(rows.len(), expected, "{what}: {of}");
                    assert_eq!(total, json!(expected), "{what}: {of}");
                }
                let up = list(&app, cookies, "town_asc/execute").await;
                let down = list(&app, cookies, "town_desc/execute").await;
                assert_eq!(up == down, !whole, "{what}: the order: {up:?} {down:?}");
                let text = page(&app, "/gather/offers", cookies).await;
                for town in ["Aaltenquokka", "Zwollequokka"] {
                    assert_eq!(text.contains(town), whole, "{what}: an option: {text}");
                }
            }
        }
    });
}

/// How a person wants to be told of things is read by the kernel, which asks no plugin:
/// a guard that fails turns nobody's mail on or off.
#[test]
fn a_failing_guard_changes_nobodys_mail() {
    /// Another file of tests spends this plugin's share of mail too.
    static TURN: common::SiteLock = common::SiteLock::new("plugin:test_members");
    run_test(async {
        TURN.hold().await;
        let site = Site::guarded("b663_mail").await;
        let from = common::project_root().join("plugins/test_members");
        let read = |file: &str| std::fs::read(from.join(file)).unwrap();
        site.write("test_members", "", "");
        for file in ["test_members.info.toml", "test_members.wasm"] {
            std::fs::write(site.plugins.join("test_members").join(file), read(file)).unwrap();
        }
        site.enable("test_members").await;
        for guard in [Guard::Whole, Guard::Traps, Guard::Missing] {
            if guard == Guard::Missing {
                break_guard(&site);
            }
            // Mail is queued, and nothing here sends it.
            let app = Box::pin(site.start_with(|config| {
                config.smtp_host = Some("127.0.0.1".to_string());
                config.smtp_port = 9;
                config.smtp_encryption = "none".to_string();
                config.smtp_from_email = "no-reply@b663.example.test".to_string();
            }))
            .await;
            site.guard_mode(if guard == Guard::Traps { "trap" } else { "ok" })
                .await;
            for wants in [false, true] {
                let (id, profile, _, _) = person(&app, "mailed").await;
                sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                    .bind(profile)
                    .bind(json!({ "notify_email": wants }))
                    .execute(&app.db)
                    .await
                    .unwrap();
                let query = format!("user_id={id}&subject=Hello&body=Hello");
                let tool = "test_members_mail_user";
                let (status, said) = common::call_tool_as_member(&app, tool, &query).await;
                assert_eq!(status, 200, "{said}");
                assert_eq!(said["sent"], wants, "{guard:?}: {said}");
            }
        }
    });
}

/// The type of a profile is read when it is not in memory: a gather steered by what may
/// be any field still asks the guard, and keeps the person's own from them.
#[test]
fn a_gather_asks_about_profiles_whose_type_is_not_in_memory() {
    run_test(async {
        let (site, app) = profile_site("b663_cold").await;
        let (ada, profile, _, own) = person(&app, "cold").await;
        let sorts = json!({ "sorts": [{ "field": "fields", "direction": "asc" }] });
        people(&app, "by_any", &[ada], sorts).await;
        let listed = async |cookies: &str| {
            app.state.content_types().invalidate("profile");
            let text = page(&app, "/api/v1/query/by_any/execute", cookies).await;
            text.contains(&profile.to_string())
        };
        assert!(listed(&own).await, "the control");
        site.guard_mode("trap").await;
        app.state.items().flush_field_access_cache();
        assert!(!listed(&own).await);
    });
}

/// A gather of the translations of other content asks nobody about profiles: a guard that
/// fails about those alone hides nothing on it.
#[test]
fn a_gather_of_translations_asks_only_of_what_it_lists() {
    run_test(async {
        // No other process empties what this one remembers.
        let quiet = common::own_site::quiet_redis_url();
        let (site, app) = profile_site_on("b663_others", Some(quiet)).await;
        let types = app.state.content_types();
        types
            .add_field("profile", "field_zoo", "Zoo", "text")
            .await
            .unwrap();
        types
            .set_field_setting("profile", "field_zoo", "visibility", json!("public"))
            .await
            .unwrap();
        let note = field_guard_site::make_note(&app, "A note").await;
        let words = json!({ field_guard_site::PUBLIC: { "value": OPEN } });
        common::translate(&app.db, note, "it", "Una nota", words).await;
        let (_, profile, _, own) = person(&app, "others").await;
        let field = format!("fields.{}", field_guard_site::PUBLIC);
        let definition = {
            json!({ "base_table": "item", "kinds": ["translation"], "filters": [],
                "sorts": [{ "field": "fields", "direction": "asc" }],
                "fields": [{ "field_name": "id" }, { "field_name": field, "label": "Open" }] })
        };
        let query = serde_json::from_value(json!({
            "query_id": "words", "label": "words", "plugin": "core", "definition": definition,
            "display": { "items_per_page": 10 }, "created": 0, "changed": 0,
        }))
        .unwrap();
        app.state.gather().register_query(query).await.unwrap();
        let shows_still = async || {
            let text = page(&app, "/api/v1/query/words/execute", &own).await;
            assert!(
                text.contains("Una nota") || text.contains("\"id\""),
                "{text}"
            );
            text.contains(OPEN)
        };
        let shows = async || {
            app.state.items().flush_field_access_cache();
            shows_still().await
        };
        assert!(shows().await, "the control");
        guard_traps_at_z(&site, &app).await;
        assert!(shows().await, "no profile has a translation");
        common::translate(&app.db, profile, "it", "Profilo", json!({ TOWN: "Ergens" })).await;
        assert!(!shows().await, "one of a profile may be among them now");

        // Not read for each listing: what was answered stays while nobody translates a
        // profile, which a statement past the service does not tell, and a save does.
        let gone = sqlx::query("DELETE FROM item WHERE host_id = $1")
            .bind(profile)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(gone.rows_affected(), 1);
        assert!(shows().await, "the last one is gone");
        common::translate(&app.db, profile, "it", "Profilo", json!({ TOWN: "Ergens" })).await;
        assert!(shows_still().await, "the answer is remembered");
        sqlx::query("DELETE FROM item WHERE host_id = $1")
            .bind(profile)
            .execute(&app.db)
            .await
            .unwrap();
        let admin = trovato_kernel::tap::UserContext::administrator(uuid::Uuid::nil(), vec![]);
        app.state
            .items()
            .save_translation(profile, "it", "Profilo", &json!({ TOWN: "Ergens" }), &admin)
            .await
            .unwrap();
        assert!(!shows_still().await, "somebody translated a profile");
    });
}

/// A field the guard keeps from somebody, while it answers, steers no gather for them
/// either, whoever they are beside an administrator.
#[test]
fn a_field_the_guard_denies_steers_no_gather() {
    run_test(async {
        let (_site, app) = profile_site("b663_denied").await;
        let (ada, first, _, own) = person(&app, "denied_a").await;
        let (bert, second, _, _) = person(&app, "denied_b").await;
        let (_, manager) = common::user_holding(&app, "denied_m", &["administer users"]).await;
        let (_, administrator) = common::owned_login(&app, "denied_x", true).await;
        for (profile, says) in [(first, "Aaltenquokka"), (second, "Zwollequokka")] {
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(profile)
                .bind(json!({ PRIVATE: says }))
                .execute(&app.db)
                .await
                .unwrap();
        }
        let both = [ada, bert];
        let field = format!("fields.{PRIVATE}");
        let fixed = json!({ "filters": [
            { "field": field, "operator": "equals", "value": "Aaltenquokka" }] });
        people(&app, "denied_word", &both, fixed).await;
        let mut offered = json!({ "field": field, "operator": "equals", "value": "",
            "exposed": true, "exposed_label": "Private" });
        offered["widget"] = json!({ "type": "dynamic_options", "source_field": field });
        people(
            &app,
            "denied_offers",
            &both,
            json!({ "filters": [offered] }),
        )
        .await;
        for way in ["asc", "desc"] {
            let sorts = json!({ "sorts": [{ "field": field, "direction": way }] });
            people(&app, &format!("denied_{way}"), &both, sorts).await;
        }
        let listed = async |cookies: &str, query: &str| -> Vec<Value> {
            let text = page(&app, &format!("/api/v1/query/{query}/execute"), cookies).await;
            let answer: Value = serde_json::from_str(&text).unwrap();
            let rows = answer["data"].as_array().expect(&text);
            rows.iter().map(|row| row["id"].clone()).collect()
        };
        let mut told = Vec::new();
        for (who, cookies, shown) in [
            ("a visitor", "", false),
            ("the person", own.as_str(), false),
            ("who administers accounts", manager.as_str(), false),
            ("an administrator", administrator.as_str(), true),
        ] {
            if listed(cookies, "denied_word").await.len() != usize::from(shown) {
                told.push(format!("{who}: a filter"));
            }
            let (up, down) = (
                listed(cookies, "denied_asc"),
                listed(cookies, "denied_desc"),
            );
            if (up.await != down.await) != shown {
                told.push(format!("{who}: the order"));
            }
            let text = page(&app, "/gather/denied_offers", cookies).await;
            // An administrator's rows have the words too.
            if !shown
                && ["Aaltenquokka", "Zwollequokka"]
                    .iter()
                    .any(|w| text.contains(w))
            {
                told.push(format!("{who}: an option"));
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}
