#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B663 for the profiles of people (BG11 part 14): while an enabled plugin that guards
//! fields is missing or fails to answer, no field a site added to its profiles leaves
//! it, whatever its visibility; a person still changes their account, and nothing of
//! their profile is lost. `field_guard_paths_test` asks the same of other items, and
//! its export test has a profile too.
//!
//! The control of each path is the same site with the plugin whole. Requires Postgres,
//! Redis and the plugins of `scripts/ci-build-plugins.sh`.

mod common;
#[path = "field_guard_site/mod.rs"]
mod field_guard_site;
#[path = "common/profile_site.rs"]
mod people_forms;

use axum::body::Body;
use axum::http::{Request, header};
use common::{TestApp, run_test};
use field_guard_site::{OPEN, PRIVATE, SECRET, Site, get, visitor};
use serde_json::{Value, json};
use uuid::Uuid;

/// Break the guard's module, as a bad copy of a release does.
fn break_guard(site: &Site) {
    std::fs::write(site.guard_file("wasm"), "not a module").unwrap();
}

/// The body of a page, which must be `200`.
async fn page(app: &TestApp, path: &str, cookies: &str) -> String {
    let (status, body) = get(app, path, cookies).await;
    assert_eq!(status, 200, "{path}: {body}");
    body
}

/// `text` gives neither the guarded field nor the unguarded one.
fn holds_no_field(what: &str, text: &str) {
    assert!(!text.contains(SECRET), "{what} gives the field: {text}");
    assert!(!text.contains(OPEN), "{what} gives a field: {text}");
}

/// The site's own field of a profile, open to everybody, of which the guard says
/// nothing. [`PRIVATE`] is one of a profile as well, open too, which the guard denies.
const TOWN: &str = "field_town";
/// A box, which a browser posts only when it is ticked.
const FLAG: &str = "field_flag";
const PROFILE_PAGE: &str = "/user/profile";
const PROFILE_FORM: &str = "user_profile_form";

/// How a guard answers, or fails to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Guard {
    Whole,
    Traps,
    Missing,
}

/// [`Site::guarded`], whose profiles have fields open to everybody, and may be read by
/// everybody.
async fn profile_site(label: &str) -> (Site, TestApp) {
    let site = Site::guarded(label).await;
    let app = Box::pin(site.start()).await;
    let types = app.state.content_types();
    for (name, kind) in [(TOWN, "text"), (PRIVATE, "text"), (FLAG, "boolean")] {
        types
            .add_field("profile", name, name, kind)
            .await
            .expect("a field of a profile");
        types
            .set_field_setting("profile", name, "visibility", json!("public"))
            .await
            .expect("its visibility");
    }
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) \
         SELECT id, unnest(ARRAY['access content', 'access user profiles']) FROM roles \
         WHERE tenant_id IS NULL AND machine_name IN ('anonymous', 'authenticated') \
         ON CONFLICT DO NOTHING",
    )
    .execute(&app.db)
    .await
    .unwrap();
    app.state.permissions().invalidate_all();
    (site, app)
}

/// Make the guard of `site` be as `guard` says: a server that runs goes on for one that
/// answers or traps, and another is started without a missing one.
async fn guard_is(site: &Site, app: TestApp, guard: Guard) -> TestApp {
    match guard {
        Guard::Whole | Guard::Traps => {
            let mode = if guard == Guard::Traps { "trap" } else { "ok" };
            site.guard_mode(mode).await;
            app.state.items().flush_field_access_cache();
            app
        }
        Guard::Missing => {
            break_guard(site);
            Box::pin(site.start()).await
        }
    }
}

/// An account whose profile says [`OPEN`] and [`SECRET`]: its id, its profile's, its
/// name and its cookies.
async fn person(app: &TestApp, prefix: &str) -> (Uuid, Uuid, String, String) {
    let (id, cookies) = common::user_holding(app, prefix, &["use tool api"]).await;
    let profile = trovato_kernel::content::profile_kind::for_editing(&app.db, id)
        .await
        .unwrap()
        .expect("the account's profile");
    sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
        .bind(profile)
        .bind(json!({ TOWN: OPEN, PRIVATE: SECRET, FLAG: true, "notify_email": false }))
        .execute(&app.db)
        .await
        .unwrap();
    app.state.items().invalidate(profile);
    let name = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    (id, profile, name, cookies)
}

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

/// The fields of `profile` as stored.
async fn stored(app: &TestApp, profile: Uuid) -> Value {
    sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
        .bind(profile)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Post the form `id` of the page `html` to `to`, with `typed` over what it holds; an
/// empty value unticks a box.
async fn post_form(
    app: &TestApp,
    cookies: &str,
    html: &str,
    (id, to): (&str, &str),
    typed: &[(&str, &str)],
) -> String {
    let form = common::form_in(html, id).unwrap_or_else(|| panic!("no {id} in {html}"));
    let mut sent = people_forms::values_of(form);
    for (name, value) in typed {
        sent.retain(|(n, _)| n != name);
        if !value.is_empty() || *name != FLAG {
            sent.push(((*name).to_string(), (*value).to_string()));
        }
    }
    let mut body = url::form_urlencoded::Serializer::new(String::new());
    body.extend_pairs(sent);
    let request = Request::post(to)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body.finish()))
        .unwrap();
    let answer = app.request_with_cookies(request, cookies).await;
    let status = answer.status();
    let said = axum::body::to_bytes(answer.into_body(), usize::MAX)
        .await
        .unwrap();
    let said = String::from_utf8_lossy(&said).into_owned();
    assert_eq!(status, 200, "{said}");
    said
}

/// What the account's form on `html` holds for `name`; `None` when it has no such input.
fn held(html: &str, name: &str) -> Option<String> {
    let form = common::form_in(html, PROFILE_FORM).expect("the account's form");
    let found = people_forms::values_of(form)
        .into_iter()
        .find(|(n, _)| n == name);
    found.map(|(_, value)| value)
}

/// A broken plugin keeps nobody from their account: its form is there without the
/// profile's fields, and the display name, the mail address and the password are saved
/// while every value of the profile stays.
#[test]
fn a_person_still_changes_their_account() {
    run_test(async {
        let (site, mut app) = profile_site("b663_account").await;
        for guard in [Guard::Traps, Guard::Missing] {
            app = Box::pin(guard_is(&site, app, guard)).await;
            let (id, profile, name, cookies) = person(&app, "account").await;
            let before = stored(&app, profile).await;
            let html = page(&app, PROFILE_PAGE, &cookies).await;
            holds_no_field("the form", &html);
            for hidden in [TOWN, PRIVATE, FLAG, "notify_email", "quiet_hours_start"] {
                assert!(!html.contains(hidden), "{guard:?}: {hidden}: {html}");
            }
            let to = (PROFILE_FORM, PROFILE_PAGE);
            let mail = format!("new-{name}@example.com");
            let typed = [
                ("display_name", "Ada of Assen"),
                ("mail", mail.as_str()),
                ("current_password", "test-password-123"),
            ];
            let said = post_form(&app, &cookies, &html, to, &typed).await;
            assert!(said.contains("Profile updated"), "{guard:?}: {said}");
            let (shown, waits): (String, Option<String>) = sqlx::query_as(
                "SELECT display_name, data->>'pending_email' FROM users WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert_eq!(shown, "Ada of Assen", "{guard:?}");
            assert_eq!(waits.as_deref(), Some(mail.as_str()), "{guard:?}");
            let to = ("user_password_change", "/user/password");
            let typed = [
                ("current_password", "test-password-123"),
                ("new_password", "another-password-456"),
                ("confirm_password", "another-password-456"),
            ];
            post_form(&app, &cookies, &said, to, &typed).await;
            app.login(&name, "another-password-456").await;
            assert_eq!(stored(&app, profile).await, before, "{guard:?}");
        }
    });
}

/// A form drawn before the guard failed and posted while it does: the account is saved,
/// nothing of the profile is, and what was typed of it is still on the form, which saves
/// it when the guard is back. One drawn meanwhile and posted later takes nothing away.
#[test]
fn a_form_posted_across_a_failure_loses_nothing() {
    run_test(async {
        let (site, mut app) = profile_site("b663_across").await;
        let to = (PROFILE_FORM, PROFILE_PAGE);
        for guard in [Guard::Traps, Guard::Missing] {
            let (id, profile, _, cookies) = person(&app, "across").await;
            let before = stored(&app, profile).await;
            let alone = page(&app, PROFILE_PAGE, &cookies).await;
            let html = page(&app, PROFILE_PAGE, &cookies).await;
            assert_eq!(held(&html, TOWN).as_deref(), Some(OPEN), "the control");
            assert_eq!(held(&html, FLAG).as_deref(), Some("1"), "the control");
            assert!(!html.contains(PRIVATE), "the guard's own field");
            app = Box::pin(guard_is(&site, app, guard)).await;
            let name_now = async |app: &TestApp| -> String {
                sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
                    .bind(id)
                    .fetch_one(&app.db)
                    .await
                    .unwrap()
            };

            // The account alone was changed.
            let typed = [("display_name", "First")];
            let said = post_form(&app, &cookies, &alone, to, &typed).await;
            assert!(said.contains("Profile updated successfully."), "{said}");
            assert_eq!(name_now(&app).await, "First", "{guard:?}");
            assert_eq!(stored(&app, profile).await, before, "{guard:?}");

            // The profile was too, and something of the account is refused.
            let typed = [
                ("display_name", "Second"),
                (TOWN, "Typedtown"),
                (FLAG, ""),
                ("notify_email", "1"),
                ("timezone", "no zone!"),
            ];
            let said = post_form(&app, &cookies, &html, to, &typed).await;
            assert!(said.contains("valid timezone"), "{guard:?}: {said}");
            assert_eq!(name_now(&app).await, "First", "{guard:?}");
            assert_eq!(held(&said, TOWN).as_deref(), Some("Typedtown"), "{said}");
            assert!(!said.contains(OPEN), "nothing that is stored: {said}");

            // And once that is right, from the form that was shown again.
            let typed = [("timezone", "Europe/Amsterdam")];
            let said = post_form(&app, &cookies, &said, to, &typed).await;
            assert!(
                said.contains("Your account was saved."),
                "{guard:?}: {said}"
            );
            assert!(!said.contains("Profile updated"), "{guard:?}: {said}");
            assert_eq!(name_now(&app).await, "Second", "{guard:?}");
            assert_eq!(stored(&app, profile).await, before, "{guard:?}");
            assert_eq!(held(&said, TOWN).as_deref(), Some("Typedtown"), "{said}");
            assert_eq!(held(&said, FLAG), None, "the box stays unticked: {said}");
            assert_eq!(held(&said, "notify_email").as_deref(), Some("1"), "{said}");
            holds_no_field("the form shown again", &said);
            let meanwhile = page(&app, PROFILE_PAGE, &cookies).await;

            // The guard is back.
            site.write_guard();
            if guard == Guard::Missing {
                app = Box::pin(site.start()).await;
            }
            app = Box::pin(guard_is(&site, app, Guard::Whole)).await;
            let typed = [("display_name", "Third")];
            let after = post_form(&app, &cookies, &meanwhile, to, &typed).await;
            assert!(after.contains("Profile updated successfully."), "{after}");
            assert_eq!(name_now(&app).await, "Third", "{guard:?}");
            assert_eq!(stored(&app, profile).await, before, "{guard:?}");
            let after = post_form(&app, &cookies, &said, to, &[]).await;
            assert!(after.contains("Profile updated successfully."), "{after}");
            let now = stored(&app, profile).await;
            assert_eq!(now[TOWN], "Typedtown", "{guard:?}");
            assert_eq!(now[FLAG], false, "{guard:?}");
            assert_eq!(now["notify_email"], true, "{guard:?}");
            assert_eq!(now[PRIVATE], SECRET, "{guard:?}");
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

/// The sentence that says who sees a field promises no more than the site gives once
/// the plugin is back: to an administrator, who is shown the fields all the while.
#[test]
fn the_form_says_at_most_while_a_guard_is_missing() {
    run_test(async {
        let (site, mut app) = profile_site("b663_said").await;
        let (_, cookies) = common::owned_login(&app, "said", true).await;
        for guard in [Guard::Whole, Guard::Missing] {
            app = Box::pin(guard_is(&site, app, guard)).await;
            let html = page(&app, PROFILE_PAGE, &cookies).await;
            let said = "At most everybody who may see your profile sees this.";
            assert!(html.contains(said), "{guard:?}: {html}");
            assert!(!html.contains("Everybody who may see"), "{guard:?}: {html}");
        }
    });
}

/// What was typed while the guard failed is saved from the form that was shown again, and
/// what another tab changed meanwhile is not put back with it.
#[test]
fn a_withheld_save_is_made_later_with_no_old_value() {
    run_test(async {
        let (site, mut app) = profile_site("b663_later").await;
        let to = (PROFILE_FORM, PROFILE_PAGE);
        let (_, profile, _, cookies) = person(&app, "later").await;
        let one = page(&app, PROFILE_PAGE, &cookies).await;
        let two = page(&app, PROFILE_PAGE, &cookies).await;
        let typed = [("notify_email", "1"), (FLAG, "")];
        let said = post_form(&app, &cookies, &two, to, &typed).await;
        assert!(said.contains("Profile updated successfully."), "{said}");
        app = Box::pin(guard_is(&site, app, Guard::Traps)).await;
        let said = post_form(&app, &cookies, &one, to, &[(TOWN, "Typedtown")]).await;
        assert!(said.contains("Your account was saved."), "{said}");
        app = Box::pin(guard_is(&site, app, Guard::Whole)).await;
        let said = post_form(&app, &cookies, &said, to, &[]).await;
        assert!(said.contains("Profile updated successfully."), "{said}");
        let now = stored(&app, profile).await;
        assert_eq!(now[TOWN], "Typedtown");
        assert_eq!(now["notify_email"], true, "of the other tab");
        assert_eq!(now[FLAG], false, "of the other tab");
    });
}

/// Let the guard trap when it is asked about a name with a `z` and about nothing else.
async fn guard_traps_at_z(site: &Site, app: &TestApp) {
    site.guard_mode("zz").await;
    app.state.items().flush_field_access_cache();
}

/// A guard that answers about what was typed and fails about something else that is
/// stored: the person is told, and nothing that was emptied comes back as if it had been
/// saved.
#[test]
fn a_guard_that_fails_about_another_field_keeps_nobody_from_their_account() {
    run_test(async {
        let (site, app) = profile_site("b663_other").await;
        let to = (PROFILE_FORM, PROFILE_PAGE);
        app.state
            .content_types()
            .add_field("profile", "field_year", "Year", "integer")
            .await
            .unwrap();
        // One emptied value is an empty text, the other no value at all.
        for (field, typed) in [(TOWN, "Typedtown"), (TOWN, ""), ("field_year", "")] {
            site.guard_mode("ok").await;
            app.state.items().flush_field_access_cache();
            let (id, profile, _, cookies) = person(&app, "other").await;
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(profile)
                .bind(json!({ "field_zoo": "kept", "field_year": 1999 }))
                .execute(&app.db)
                .await
                .unwrap();
            app.state.items().invalidate(profile);
            let html = page(&app, PROFILE_PAGE, &cookies).await;
            guard_traps_at_z(&site, &app).await;
            let before = stored(&app, profile).await;
            assert_ne!(held(&html, field).as_deref(), Some(typed), "the control");
            let sent = [(field, typed), ("display_name", "Ada")];
            let said = post_form(&app, &cookies, &html, to, &sent).await;
            assert!(
                said.contains("Your account was saved."),
                "{typed:?}: {said}"
            );
            assert_eq!(held(&said, field).as_deref(), Some(typed), "{said}");
            assert_eq!(stored(&app, profile).await, before, "{typed:?}");
            let name: String = sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(name, "Ada", "{typed:?}");
        }
    });
}

/// The guard begins to fail between the form's own question and the save's: another save
/// has the profile hold more while this one waits for its turn, and it is asked again.
#[test]
fn a_guard_that_fails_during_the_save_keeps_nobody_from_their_account() {
    run_test(async {
        let (site, app) = profile_site("b663_during").await;
        let to = (PROFILE_FORM, PROFILE_PAGE);
        let (id, profile, _, cookies) = person(&app, "during").await;
        let html = page(&app, PROFILE_PAGE, &cookies).await;
        guard_traps_at_z(&site, &app).await;
        let mut gate = app.db.begin().await.unwrap();
        let held_by: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *gate)
            .await
            .unwrap();
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR NO KEY UPDATE")
            .bind(id)
            .execute(&mut *gate)
            .await
            .unwrap();
        let meanwhile = async {
            let hangs = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
                )
                .bind(held_by)
                .fetch_one(site.pool())
                .await
                .unwrap();
                if waiting > 0 {
                    break;
                }
                assert!(std::time::Instant::now() < hangs, "nobody waits");
                tokio::task::yield_now().await;
            }
            // A version of its own, as a save makes.
            let revision = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
                 SELECT $2, id, author_id, title, status, fields || '{\"field_zoo\": \"kept\"}', \
                        created FROM item WHERE id = $1",
            )
            .bind(profile)
            .bind(revision)
            .execute(&mut *gate)
            .await
            .unwrap();
            sqlx::query(
                "UPDATE item SET fields = fields || '{\"field_zoo\": \"kept\"}', \
                 current_revision_id = $2 WHERE id = $1",
            )
            .bind(profile)
            .bind(revision)
            .execute(&mut *gate)
            .await
            .unwrap();
            gate.commit().await.unwrap();
            app.state.items().invalidate(profile);
        };
        let sent = [(TOWN, "Typedtown"), ("display_name", "Ada")];
        let (said, ()) = tokio::join!(
            Box::pin(post_form(&app, &cookies, &html, to, &sent)),
            Box::pin(meanwhile)
        );
        assert!(said.contains("Your account was saved."), "{said}");
        assert_eq!(held(&said, TOWN).as_deref(), Some("Typedtown"), "{said}");
        let now = stored(&app, profile).await;
        assert_eq!(now[TOWN], OPEN);
        assert_eq!(now["field_zoo"], "kept");
        let name: String = sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(name, "Ada");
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
        let (site, app) = profile_site("b663_others").await;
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
        let shows = async || {
            app.state.items().flush_field_access_cache();
            let text = page(&app, "/api/v1/query/words/execute", &own).await;
            assert!(
                text.contains("Una nota") || text.contains("\"id\""),
                "{text}"
            );
            text.contains(OPEN)
        };
        assert!(shows().await, "the control");
        guard_traps_at_z(&site, &app).await;
        assert!(shows().await, "no profile has a translation");
        common::translate(&app.db, profile, "it", "Profilo", json!({ TOWN: "Ergens" })).await;
        assert!(!shows().await, "one of a profile may be among them now");
    });
}
