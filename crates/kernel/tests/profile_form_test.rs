#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `/user/profile` holds a person's account and their profile in one form, saved as
//! one (BG11 part 14): what a value refused in either half does to the other, what is
//! shown again, and what a plugin hears of the save.
//!
//! Requires Postgres and Redis, and the plugins of `scripts/ci-build-plugins.sh`.

mod common;
#[path = "common/profile_site.rs"]
mod profile_site;
#[path = "common/profiles.rs"]
mod profiles;

use axum::http::StatusCode;
use common::run_test;
use profile_site::{DIARY, PHONE, Person, ProfileSite, TOWN, values_of};
use serde_json::{Value, json};
use uuid::Uuid;

const PAGE: &str = "/user/profile";
const FORM: &str = "user_profile_form";
const SAVED: &str = "Profile updated successfully.";

/// What `person`'s account holds of what the form writes.
async fn account(site: &ProfileSite, person: &Person) -> (String, String, Option<String>) {
    sqlx::query_as("SELECT name, display_name, timezone FROM users WHERE id = $1")
        .bind(person.id)
        .fetch_one(&site.app.db)
        .await
        .unwrap()
}

async fn save(site: &ProfileSite, person: &Person, changes: &[(&str, &str)]) -> String {
    let (status, _, html) = site
        .submit(&person.cookies, PAGE, FORM, PAGE, changes)
        .await;
    assert_eq!(status, StatusCode::OK, "{html}");
    html
}

/// The value the form on `html` holds for `name`.
fn holds(html: &str, name: &str) -> Option<String> {
    let form = common::form_in(html, FORM).expect("the profile form");
    let found = values_of(form).into_iter().find(|(n, _)| n == name);
    found.map(|(_, value)| value)
}

/// The error shown beside the field `name`.
fn error_beside<'a>(html: &'a str, name: &str) -> Option<&'a str> {
    let marker = html
        .find(&format!(r#"id="error-{name}""#))
        .or_else(|| html.find(&format!(r#"id="error-edit-{name}""#)))?;
    let text = &html[marker..];
    let start = text.find('>')? + 1;
    Some(&text[start..text.find("</div>")?])
}

#[test]
fn the_form_holds_the_account_and_the_profile() {
    run_test(async {
        let site = ProfileSite::new("pform").await;
        let ada = site.person("pform").await;
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        for (name, value) in [
            ("name", ada.name.as_str()),
            ("mail", &format!("{}@example.com", ada.name)),
            ("display_name", ""),
            ("current_password", ""),
            ("field_town", TOWN),
            ("field_phone", PHONE),
            ("field_diary", DIARY),
            ("quiet_hours_start", ""),
        ] {
            assert_eq!(holds(&html, name).as_deref(), Some(value), "{name}");
        }
        let form = common::form_in(&html, FORM).unwrap();
        assert!(form.contains("How often to send a digest"), "{form}");
        // One button, after everything it saves.
        assert_eq!(form.matches(r#"type="submit""#).count(), 1, "{form}");
        let last = form.rfind(r#"name="field_diary""#).unwrap();
        assert!(form.find(r#"type="submit""#).unwrap() > last);
        // Nothing of an item's own form, whose title and state are the kernel's.
        for name in ["title", "status", "url_alias", "log", "menu_title"] {
            assert!(!form.contains(&format!(r#"name="{name}""#)), "{name}");
        }
    });
}

#[test]
fn one_save_writes_the_account_and_the_profile() {
    run_test(async {
        let site = ProfileSite::new("pfsave").await;
        let ada = site.person("pfsave").await;
        // What the type no longer has a field for is the person's still.
        sqlx::query("UPDATE item SET fields = fields || '{\"field_old\": \"kept\"}' WHERE id = $1")
            .bind(ada.profile)
            .execute(&site.app.db)
            .await
            .unwrap();
        let html = save(
            &site,
            &ada,
            &[
                ("display_name", "Ada of Assen"),
                ("timezone", "Europe/Amsterdam"),
                ("digest_frequency", "daily"),
                ("quiet_hours_start", "22:30"),
                ("notify_email", ""),
                ("field_town", "Assen"),
                ("field_phone", ""),
            ],
        )
        .await;
        assert!(html.contains(SAVED), "{html}");
        assert_eq!(holds(&html, "field_town").as_deref(), Some("Assen"));
        assert_eq!(holds(&html, "digest_frequency").as_deref(), Some("daily"));
        let (_, display_name, timezone) = account(&site, &ada).await;
        assert_eq!(display_name, "Ada of Assen");
        assert_eq!(timezone.as_deref(), Some("Europe/Amsterdam"));
        let stored = site.stored(&ada).await;
        assert_eq!(stored["digest_frequency"], "daily");
        assert_eq!(stored["quiet_hours_start"], "22:30");
        assert_eq!(stored["notify_email"], false);
        assert_eq!(stored["field_town"], "Assen");
        assert_eq!(stored["field_diary"], DIARY);
        assert_eq!(stored["field_old"], "kept");
        assert!(stored["field_phone"].as_str().is_none_or(str::is_empty));
        // The title and the state are not the form's.
        let (title, status): (String, i16) =
            sqlx::query_as("SELECT title, status FROM item WHERE id = $1")
                .bind(ada.profile)
                .fetch_one(&site.app.db)
                .await
                .unwrap();
        assert_eq!((title.as_str(), status), ("Profile", 1));
    });
}

#[test]
fn a_refused_field_value_changes_nothing_and_loses_nothing_typed() {
    run_test(async {
        let site = ProfileSite::new("pfbad").await;
        let ada = site.person("pfbad").await;
        let (before, stored) = (account(&site, &ada).await, site.stored(&ada).await);
        let html = save(
            &site,
            &ada,
            &[
                ("display_name", "Ada the Second"),
                ("timezone", "Europe/Rome"),
                ("quiet_hours_start", "25:99"),
                ("quiet_hours_end", "07:15"),
                ("digest_frequency", "weekly"),
                ("field_town", "Gieten"),
            ],
        )
        .await;
        assert!(!html.contains(SAVED), "{html}");
        let error = error_beside(&html, "quiet_hours_start").expect("an error beside the field");
        assert!(!error.trim().is_empty());
        assert_eq!(error_beside(&html, "quiet_hours_end"), None);
        for (name, typed) in [
            ("display_name", "Ada the Second"),
            ("timezone", "Europe/Rome"),
            ("quiet_hours_start", "25:99"),
            ("quiet_hours_end", "07:15"),
            ("digest_frequency", "weekly"),
            ("field_town", "Gieten"),
            ("field_diary", DIARY),
        ] {
            assert_eq!(holds(&html, name).as_deref(), Some(typed), "{name}");
        }
        assert_eq!(account(&site, &ada).await, before);
        assert_eq!(site.stored(&ada).await, stored);
        // The same form, put right, saves both.
        let (_, _, html) = site
            .submit_shown(
                &ada.cookies,
                &html,
                FORM,
                PAGE,
                &[("quiet_hours_start", "23:00")],
            )
            .await;
        assert!(html.contains(SAVED), "{html}");
        assert_eq!(account(&site, &ada).await.1, "Ada the Second");
        assert_eq!(site.stored(&ada).await["field_town"], "Gieten");
    });
}

#[test]
fn a_refused_account_value_changes_nothing_and_loses_nothing_typed() {
    run_test(async {
        let site = ProfileSite::new("pfacc").await;
        let ada = site.person("pfacc").await;
        let bert = site.newcomer("pfacc").await;
        let (before, stored) = (account(&site, &ada).await, site.stored(&ada).await);
        for (name, value, says) in [
            ("timezone", "Nowhere Land", "valid timezone"),
            ("mail", "no address", "valid email address"),
            ("name", bert.name.as_str(), "Current password is required"),
        ] {
            let html = save(
                &site,
                &ada,
                &[
                    (name, value),
                    ("field_town", "Gieten"),
                    ("digest_frequency", "never"),
                    ("quiet_hours_end", "later"),
                ],
            )
            .await;
            assert!(html.contains(says), "{name}: {html}");
            assert_eq!(holds(&html, name).as_deref(), Some(value));
            assert_eq!(holds(&html, "field_town").as_deref(), Some("Gieten"));
            assert_eq!(holds(&html, "digest_frequency").as_deref(), Some("never"));
            // Both halves say what is wrong with them at once.
            assert!(error_beside(&html, "quiet_hours_end").is_some(), "{html}");
            assert_eq!(account(&site, &ada).await, before, "{name}");
            assert_eq!(site.stored(&ada).await, stored, "{name}");
        }
    });
}

/// What only the save itself can refuse, a value somebody else has, takes the
/// account's half with it.
#[test]
fn a_value_refused_by_the_save_leaves_the_account_as_it_was() {
    run_test(async {
        let site = ProfileSite::new("pfuniq").await;
        site.add_field("field_badge", "public").await;
        let types = site.app.state.content_types();
        site.within(types.set_field_setting(
            "profile",
            "field_badge",
            "constraints",
            json!({ "unique": true }),
        ))
        .await
        .unwrap();
        let bert = site.newcomer("pfuniq").await;
        site.tell(&bert, json!({ "field_badge": "B-100" })).await;
        let ada = site.person("pfuniq").await;
        let (before, stored) = (account(&site, &ada).await, site.stored(&ada).await);
        let html = save(
            &site,
            &ada,
            &[
                ("display_name", "Not this time"),
                ("field_badge", "B-100"),
                ("field_town", "Gieten"),
            ],
        )
        .await;
        assert!(!html.contains(SAVED), "{html}");
        assert!(error_beside(&html, "field_badge").is_some(), "{html}");
        // Whose it is, is not said.
        assert!(!html.contains(&bert.name) && !html.contains(&bert.profile.to_string()));
        assert_eq!(
            holds(&html, "display_name").as_deref(),
            Some("Not this time")
        );
        assert_eq!(holds(&html, "field_town").as_deref(), Some("Gieten"));
        assert_eq!(account(&site, &ada).await, before);
        assert_eq!(site.stored(&ada).await, stored);
    });
}

/// A form writes the fields it showed and no other: one added while it was open, one
/// the person may not edit, whatever the post names.
#[test]
fn a_save_leaves_alone_what_the_form_did_not_show() {
    run_test(async {
        let site = ProfileSite::new("pfopen").await;
        let ada = site.person("pfopen").await;
        let types = site.app.state.content_types();
        site.within(types.set_field_setting(
            "profile",
            "field_diary",
            "access",
            json!({ "edit": true }),
        ))
        .await
        .unwrap();
        let (_, _, open) = site.get(&ada.cookies, PAGE).await;
        site.add_field("field_late", "public").await;
        let typed = [
            ("field_town", "Gieten"),
            ("field_late", "posted"),
            ("field_diary", "posted"),
        ];
        let (_, _, html) = site
            .submit_shown(&ada.cookies, &open, FORM, PAGE, &typed)
            .await;
        assert!(html.contains(SAVED), "{html}");
        let stored = site.stored(&ada).await;
        assert_eq!(stored["field_town"], "Gieten");
        assert_eq!(stored["field_diary"], DIARY);
        assert_eq!(stored.get("field_late"), None);
    });
}

/// The account's half has names of its own, which no field of a profile takes.
#[test]
fn a_field_cannot_take_the_name_of_the_forms_own() {
    run_test(async {
        let site = ProfileSite::plain("pfname").await;
        let types = site.app.state.content_types();
        for name in [
            "name",
            "mail",
            "display_name",
            "timezone",
            "data_retention_days",
            "current_password",
        ] {
            let added = site
                .within(types.add_field("profile", name, name, "text"))
                .await;
            assert!(added.is_err(), "{name}");
        }
        let ada = site.newcomer("pfname").await;
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        let form = common::form_in(&html, FORM).unwrap();
        assert_eq!(form.matches(r#"name="timezone""#).count(), 1);
    });
}

/// "Add another" on the form asks the server for one more value.
#[test]
fn a_field_of_several_values_takes_one_more() {
    run_test(async {
        let site = ProfileSite::new("pfmany").await;
        let types = site.app.state.content_types();
        site.within(types.add_field("profile", "field_langs", "Languages", "text"))
            .await
            .unwrap();
        sqlx::query(
            "UPDATE site_item_type SET settings = jsonb_set(settings, '{fields}', ( \
               SELECT jsonb_agg(CASE f->>'field_name' WHEN 'field_langs' \
                 THEN f || '{\"cardinality\": -1}' ELSE f END) \
               FROM jsonb_array_elements(settings->'fields') f)) \
             WHERE tenant_id = $1 AND type = 'profile'",
        )
        .bind(site.site.tenant)
        .execute(&site.app.db)
        .await
        .unwrap();
        site.within(types.reload_site(site.site.tenant))
            .await
            .unwrap();
        let ada = site.person("pfmany").await;
        site.tell(&ada, json!({ "field_langs": ["Dutch", "Drents"] }))
            .await;
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        assert_eq!(holds(&html, "field_langs[0]").as_deref(), Some("Dutch"));
        let form = common::form_in(&html, FORM).unwrap();
        let build = common::input_value_in(form, "_form_build_id").unwrap();
        let token = common::input_value_in(form, "_token").unwrap();
        for (who, cookies, more) in [
            ("the person", ada.cookies.as_str(), true),
            ("nobody", "", false),
        ] {
            let request = axum::http::Request::post("/system/ajax")
                .header("host", &site.site.host)
                .header("content-type", "application/json")
                .header("x-csrf-token", &token)
                .body(axum::body::Body::from(
                    json!({ "form_build_id": build, "_form_build_id": build,
                        "trigger": "add_field_langs", "_token": token, "values": {} })
                    .to_string(),
                ))
                .unwrap();
            let response = site.app.request_with_cookies(request, cookies).await;
            let body = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            let body = String::from_utf8_lossy(&body);
            // Two values, and the empty one the form ends with.
            assert_eq!(body.contains("field_langs[3]"), more, "{who}: {body}");
        }
    });
}

/// A plugin hears of a save once, as a change of the account, and of no item.
#[test]
fn a_save_of_both_is_told_once() {
    run_test(async {
        const PLUGIN: &str = "test_item_taps";
        let app = common::boot_with_plugins_enabled(&[PLUGIN], |config| {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        })
        .await;
        let runtime = app.state.plugin_runtime();
        assert!(
            runtime.get_plugin(PLUGIN).is_some(),
            "{:?}",
            runtime.load_errors()
        );
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS tit_log (id BIGSERIAL PRIMARY KEY, tap TEXT NOT NULL, \
             item_type TEXT NOT NULL, payload TEXT NOT NULL)",
        )
        .execute(&app.db)
        .await
        .ok();
        let name = common::username("pftap");
        profiles::forget(&app, &name);
        let made = app
            .state
            .users()
            .create(profiles::input(&name), &profiles::admin(), "admin")
            .await
            .unwrap();
        let profile = profiles::one_profile(&app.db, made.id, "a new account").await;
        let marks = vec![made.id.to_string(), profile.to_string()];
        profiles::forget_heard(&app.db, &marks);
        let cookies = app.login(&name, profiles::PASSWORD).await;
        profiles::heard_naming(&app.db, &marks).await;
        for (what, changes) in [
            (
                "both halves",
                &[("display_name", "Told once"), ("digest_frequency", "daily")][..],
            ),
            ("the account", &[("display_name", "Told again")][..]),
            ("the profile", &[("digest_frequency", "weekly")][..]),
        ] {
            let page = app
                .request_with_cookies(
                    axum::http::Request::get(PAGE)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                    &cookies,
                )
                .await;
            let html = text(page).await;
            let form = common::form_in(&html, FORM).unwrap();
            let mut sent = values_of(form);
            for (name, value) in changes {
                sent.retain(|(n, _)| n != name);
                sent.push(((*name).to_string(), (*value).to_string()));
            }
            let body: Vec<String> = sent
                .iter()
                .map(|(n, v)| format!("{}={}", urlencoding::encode(n), urlencoding::encode(v)))
                .collect();
            let request = axum::http::Request::post(PAGE)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(axum::body::Body::from(body.join("&")))
                .unwrap();
            let html = text(app.request_with_cookies(request, &cookies).await).await;
            assert!(html.contains(SAVED), "{what}: {html}");
            let heard = profiles::heard_naming(&app.db, &marks).await;
            let taps: Vec<&str> = heard.iter().map(|(tap, _)| tap.as_str()).collect();
            assert_eq!(taps, ["user_update"], "{what}: {heard:?}");
        }
        let (display, fields): (String, Value) = sqlx::query_as(
            "SELECT u.display_name, i.fields FROM users u JOIN item i ON i.author_id = u.id \
             AND i.kind = 4 WHERE u.id = $1",
        )
        .bind(made.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            (display.as_str(), &fields["digest_frequency"]),
            ("Told again", &json!("weekly"))
        );
        let _: Uuid = profile;
    });
}

async fn text(response: axum::response::Response) -> String {
    let body = axum::body::to_bytes(response.into_body(), 16 << 20)
        .await
        .unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

/// Post `sent` and no more, with the token and the state of the form on `html`.
async fn post_only(
    site: &ProfileSite,
    person: &Person,
    html: &str,
    sent: &[(&str, &str)],
) -> String {
    let form = common::form_in(html, FORM).expect("the profile form");
    let mut all = vec![
        ("_token", common::input_value_in(form, "_token").unwrap()),
        (
            "_form_build_id",
            common::input_value_in(form, "_form_build_id").unwrap(),
        ),
    ];
    all.extend(sent.iter().map(|(n, v)| (*n, (*v).to_string())));
    let body: Vec<String> = all
        .iter()
        .map(|(n, v)| format!("{}={}", urlencoding::encode(n), urlencoding::encode(v)))
        .collect();
    let request = axum::http::Request::post(PAGE)
        .header("host", &site.site.host)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(body.join("&")))
        .unwrap();
    text(
        site.app
            .request_with_cookies(request, &person.cookies)
            .await,
    )
    .await
}

/// A program that posts the account's elements, as it did before the form held the
/// profile, changes nothing of the profile; one that posts a field changes that field.
#[test]
fn what_is_not_posted_of_the_profile_stays_as_it_is() {
    run_test(async {
        let site = ProfileSite::new("pfpart").await;
        site.add_field("field_langs", "private").await;
        site.redefine("field_langs", json!({ "cardinality": -1 }))
            .await;
        let ada = site.person("pfpart").await;
        site.tell(&ada, json!({ "field_langs": ["Dutch", "Drents"] }))
            .await;
        let mail = format!("{}@example.com", ada.name);
        let account_of = |zone: &'static str| {
            [
                ("name", ada.name.clone()),
                ("mail", mail.clone()),
                ("timezone", zone.to_string()),
                ("current_password", String::new()),
            ]
        };
        let mut before = site.stored(&ada).await;
        for (zone, posted, changes) in [
            ("Europe/Rome", None, json!({})),
            (
                "Europe/Paris",
                Some(("field_phone", "555-0100")),
                json!({ "field_phone": "555-0100" }),
            ),
            (
                "Europe/Oslo",
                Some(("field_langs[0]", "Frisian")),
                json!({ "field_langs": ["Frisian"] }),
            ),
        ] {
            let (_, _, html) = site.get(&ada.cookies, PAGE).await;
            let fields = account_of(zone);
            let mut sent: Vec<(&str, &str)> =
                fields.iter().map(|(n, v)| (*n, v.as_str())).collect();
            sent.extend(posted);
            let html = post_only(&site, &ada, &html, &sent).await;
            assert!(html.contains(SAVED), "{zone}: {html}");
            assert_eq!(account(&site, &ada).await.2.as_deref(), Some(zone));
            for (name, value) in changes.as_object().unwrap() {
                before[name] = value.clone();
            }
            assert_eq!(site.stored(&ada).await, before, "{zone}");
        }

        // The whole form without the element of one field: that one stays, and a box
        // that is unticked is still unticked.
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        let form = common::form_in(&html, FORM).unwrap();
        let whole = values_of(form);
        let sent: Vec<(&str, &str)> = whole
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .filter(|(n, _)| {
                ![
                    "_token",
                    "_form_build_id",
                    "field_town",
                    "notify_email",
                    "field_phone",
                ]
                .contains(n)
            })
            .chain([("field_phone", "")])
            .collect();
        let html = post_only(&site, &ada, &html, &sent).await;
        assert!(html.contains(SAVED), "{html}");
        let stored = site.stored(&ada).await;
        assert_eq!(stored["field_town"], TOWN);
        assert_eq!(stored["notify_email"], false);
        assert_eq!(stored["field_langs"], json!(["Frisian"]));
        assert!(stored["field_phone"].as_str().is_none_or(str::is_empty));
    });
}

/// Two saves at once of one person's page, each of another field: both stay.
#[test]
fn two_saves_at_once_of_two_fields_keep_both() {
    run_test(async {
        let site = ProfileSite::new("pftwo").await;
        let ada = site.person("pftwo").await;
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        let db = &site.app.db;
        let mut gate = db.begin().await.unwrap();
        let held: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *gate)
            .await
            .unwrap();
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR NO KEY UPDATE")
            .bind(ada.id)
            .execute(&mut *gate)
            .await
            .unwrap();
        let account = [
            ("name", ada.name.clone()),
            ("mail", format!("{}@example.com", ada.name)),
        ];
        let post = async |name: &'static str, value: &'static str| {
            let mut sent: Vec<(&str, &str)> =
                account.iter().map(|(n, v)| (*n, v.as_str())).collect();
            sent.push((name, value));
            post_only(&site, &ada, &html, &sent).await
        };
        // Lets go once both wait at the account, with their decisions taken.
        let let_go = async {
            let hangs = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let mut asking = db.begin().await.unwrap();
                sqlx::raw_sql("SET LOCAL ROLE NONE")
                    .execute(&mut *asking)
                    .await
                    .unwrap();
                let waiting: i64 = sqlx::query_scalar(
                    "WITH first AS (SELECT pid FROM pg_stat_activity \
                       WHERE $1 = ANY(pg_blocking_pids(pid))) \
                     SELECT count(DISTINCT pid) FROM pg_stat_activity \
                     WHERE pid IN (SELECT pid FROM first) \
                       OR pg_blocking_pids(pid) && (SELECT array_agg(pid) FROM first)",
                )
                .bind(held)
                .fetch_one(&mut *asking)
                .await
                .unwrap();
                asking.rollback().await.unwrap();
                if waiting >= 2 {
                    break;
                }
                assert!(std::time::Instant::now() < hangs, "{waiting} of two wait");
                tokio::task::yield_now().await;
            }
            gate.rollback().await.unwrap();
        };
        let (one, two, ()) = tokio::join!(
            Box::pin(post("field_town", "Gieten")),
            Box::pin(post("field_phone", "555-0100")),
            Box::pin(let_go)
        );
        assert!(one.contains(SAVED), "{one}");
        assert!(two.contains(SAVED), "{two}");
        let stored = site.stored(&ada).await;
        assert_eq!(stored["field_town"], "Gieten");
        assert_eq!(stored["field_phone"], "555-0100");
        assert_eq!(stored["field_diary"], DIARY);
    });
}

/// A field of more than one part of which one is posted keeps the others; a box that is
/// not ticked is one that was unticked only where the form is posted whole.
#[test]
fn a_part_that_is_not_posted_stays_as_it_is() {
    run_test(async {
        let site = ProfileSite::new("pfbits").await;
        for (name, kind) in [
            ("field_site", "Link"),
            ("field_when", "DateTime"),
            ("field_about", "TextLong"),
        ] {
            site.add_field(name, "private").await;
            site.redefine(name, json!({ "field_type": kind })).await;
        }
        let ada = site.person("pfbits").await;
        site.tell(
            &ada,
            json!({
                "field_site": { "uri": "https://example.org", "title": "Mine", "new_tab": true },
                "field_when": { "value": "2026-12-01T22:00", "zone": "America/New_York" },
                "field_about": { "value": "Runs.", "format": "plain_text" },
            }),
        )
        .await;
        let mail = format!("{}@example.com", ada.name);
        let account = [("name", ada.name.as_str()), ("mail", mail.as_str())];
        let mut stored = site.stored(&ada).await;
        for (sent, field, part, now) in [
            (
                ("field_site", "https://example.com"),
                "field_site",
                "uri",
                "https://example.com",
            ),
            (("field_site_title", "Ours"), "field_site", "title", "Ours"),
            (
                ("field_when", "2026-12-02T22:00"),
                "field_when",
                "value",
                "2026-12-02T22:00",
            ),
            (("field_about", "Walks."), "field_about", "value", "Walks."),
        ] {
            let (_, _, html) = site.get(&ada.cookies, PAGE).await;
            let mut all = account.to_vec();
            all.push(sent);
            let html = post_only(&site, &ada, &html, &all).await;
            assert!(html.contains(SAVED), "{sent:?}: {html}");
            stored[field][part] = json!(now);
            let mut found = site.stored(&ada).await;
            // The kernel's own reading of the time.
            found["field_when"]["utc"] = stored["field_when"]["utc"].clone();
            assert_eq!(found, stored, "{sent:?}");
        }
        // The whole form, its box unticked.
        let html = save(&site, &ada, &[("field_site_new_tab", "")]).await;
        assert!(html.contains(SAVED), "{html}");
        let link = &site.stored(&ada).await["field_site"];
        assert_eq!(
            *link,
            json!({ "uri": "https://example.com", "title": "Ours" })
        );
    });
}

/// The same of a field whose parts a plugin declares.
#[test]
fn a_part_a_plugin_declares_stays_when_it_is_not_posted() {
    run_test(async {
        const PLUGIN: &str = "trovato_field_kind_ref";
        let own = common::migrated_db::migrated_scratch_db("bg11p14_part").await;
        trovato_kernel::plugin::status::install_plugin(own.pool(), PLUGIN, "0.108.0")
            .await
            .unwrap();
        let app = common::TestApp::with_config(|config| {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
            config.database_url = own.url();
        })
        .await;
        app.state
            .content_types()
            .add_field(
                "profile",
                "field_spot",
                "Spot",
                &format!("plugin:{PLUGIN}:point"),
            )
            .await
            .unwrap();
        let name = common::username("pfspot");
        let made = app
            .state
            .users()
            .create(profiles::input(&name), &profiles::admin(), "admin")
            .await
            .unwrap();
        let profile = profiles::one_profile(&app.db, made.id, "a new account").await;
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(profile)
            .bind(json!({ "field_spot": { "lat": 52.5, "lon": 6.5, "label": "Start" } }))
            .execute(&app.db)
            .await
            .unwrap();
        let cookies = app.login(&name, profiles::PASSWORD).await;
        let get = axum::http::Request::get(PAGE)
            .body(axum::body::Body::empty())
            .unwrap();
        let html = text(app.request_with_cookies(get, &cookies).await).await;
        let form = common::form_in(&html, FORM).unwrap();
        let body: Vec<String> = [
            ("_token", common::input_value_in(form, "_token").unwrap()),
            (
                "_form_build_id",
                common::input_value_in(form, "_form_build_id").unwrap(),
            ),
            ("name", common::input_value_in(form, "name").unwrap()),
            ("mail", common::input_value_in(form, "mail").unwrap()),
            ("field_spot_lat", "53.5".to_string()),
        ]
        .iter()
        .map(|(n, v)| format!("{n}={}", urlencoding::encode(v)))
        .collect();
        let post = axum::http::Request::post(PAGE)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(body.join("&")))
            .unwrap();
        let html = text(app.request_with_cookies(post, &cookies).await).await;
        assert!(html.contains(SAVED), "{html}");
        let spot: Value = sqlx::query_scalar("SELECT fields->'field_spot' FROM item WHERE id = $1")
            .bind(profile)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(spot, json!({ "lat": 53.5, "lon": 6.5, "label": "Start" }));
    });
}

/// A field of sections that asks for a number of them asks who has none for nothing, and
/// who gives it one for all.
#[test]
fn a_field_of_sections_nobody_filled_in_stops_no_other_change() {
    run_test(async {
        let site = ProfileSite::new("pfsect").await;
        site.add_field("field_runs", "private").await;
        site.redefine(
            "field_runs",
            json!({
                "field_type": { "Compound": { "allowed_types": ["run"], "min_items": 2,
                    "max_items": null } },
                "settings": { "visibility": "private", "section_types": [{
                    "machine_name": "run", "label": "Run", "fields": [{ "field_name": "where",
                        "field_type": { "Text": { "max_length": null } }, "label": "Where" }] }] },
            }),
        )
        .await;
        let ada = site.newcomer("pfsect").await;
        let runs = |places: &[&str]| {
            let all: Vec<Value> = places
                .iter()
                .enumerate()
                .map(|(i, at)| json!({ "type": "run", "weight": i, "data": { "where": at } }))
                .collect();
            json!({ "sections": all }).to_string()
        };
        // What the script on the page reads.
        let asks = |html: &str| {
            let at = html.find("data-config=\"").expect("the widget's settings");
            let config = &html[at..at + html[at..].find('>').unwrap()];
            config.contains("min_items&quot;:2")
        };
        let html = save(&site, &ada, &[("timezone", "Europe/Rome")]).await;
        assert!(html.contains(SAVED), "{html}");
        assert!(!asks(&html), "{html}");
        let before = site.stored(&ada).await;
        assert_eq!(before.get("field_runs"), None);
        let html = save(&site, &ada, &[("field_runs", &runs(&["Assen"]))]).await;
        assert!(html.contains("requires at least 2"), "{html}");
        assert_eq!(site.stored(&ada).await, before);
        let html = save(&site, &ada, &[("field_runs", &runs(&["Assen", "Gieten"]))]).await;
        assert!(html.contains(SAVED), "{html}");
        assert!(asks(&html), "{html}");
        let html = save(&site, &ada, &[("field_runs", &runs(&[]))]).await;
        assert!(html.contains("requires at least 2"), "{html}");
        let kept = &site.stored(&ada).await["field_runs"]["sections"];
        assert_eq!(kept.as_array().map(Vec::len), Some(2));
    });
}

/// A list of boxes is shown again as it was sent, not as it is stored.
#[test]
fn a_refused_form_shows_the_boxes_as_they_were_ticked() {
    run_test(async {
        let site = ProfileSite::new("pftick").await;
        site.add_field("field_days", "private").await;
        site.redefine(
            "field_days",
            json!({ "field_type": "List", "cardinality": -1, "settings": {
                "visibility": "private", "allowed_values": [
                    { "key": "mon", "label": "Monday" }, { "key": "tue", "label": "Tuesday" }] } }),
        )
        .await;
        let ada = site.person("pftick").await;
        site.tell(&ada, json!({ "field_days": ["mon"] })).await;
        let ticked = |html: &str| -> Vec<String> {
            let form = common::form_in(html, FORM).unwrap();
            let all = values_of(form).into_iter();
            all.filter(|(n, _)| n == "field_days[]")
                .map(|(_, v)| v)
                .collect()
        };
        for ticks in [vec!["tue"], vec![]] {
            let (_, _, html) = site.get(&ada.cookies, PAGE).await;
            assert_eq!(ticked(&html), ["mon"]);
            let whole = values_of(common::form_in(&html, FORM).unwrap());
            let sent: Vec<(&str, &str)> = whole
                .iter()
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .filter(|(n, _)| {
                    ![
                        "_token",
                        "_form_build_id",
                        "field_days[]",
                        "quiet_hours_end",
                    ]
                    .contains(n)
                })
                .chain([("quiet_hours_end", "later")])
                .chain(ticks.iter().map(|t| ("field_days[]", *t)))
                .collect();
            let html = post_only(&site, &ada, &html, &sent).await;
            assert!(!html.contains(SAVED), "{html}");
            assert_eq!(ticked(&html), ticks);
        }
    });
}

/// A form the release before drew held the account alone: whatever is posted with it,
/// the profile stays as it is.
#[test]
fn a_form_from_before_the_profile_was_on_it_leaves_it() {
    run_test(async {
        let site = ProfileSite::new("pfold").await;
        let ada = site.person("pfold").await;
        let before = site.stored(&ada).await;
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        let form = common::form_in(&html, FORM).unwrap();
        let changed = sqlx::query(
            "UPDATE form_state_cache SET state = (state - 'item_id' - 'item_type') || \
             '{\"rendered_fields\": [\"name\", \"mail\", \"display_name\", \"timezone\", \
               \"data_retention_days\", \"current_password\"]}' WHERE form_build_id = $1",
        )
        .bind(common::input_value_in(form, "_form_build_id").unwrap())
        .execute(&site.app.db)
        .await
        .unwrap();
        assert_eq!(changed.rows_affected(), 1);
        let (_, _, html) = site
            .submit_shown(
                &ada.cookies,
                &html,
                FORM,
                PAGE,
                &[("timezone", "Europe/Rome"), ("field_town", "Gieten")],
            )
            .await;
        assert!(html.contains(SAVED), "{html}");
        let zone = account(&site, &ada).await.2;
        assert_eq!(zone.as_deref(), Some("Europe/Rome"));
        assert_eq!(site.stored(&ada).await, before);
    });
}

/// A field somebody made required asks for a value from who gives it one, and does not
/// keep a person who never had one from the rest of their account.
#[test]
fn a_required_field_never_filled_in_stops_no_other_change() {
    run_test(async {
        let site = ProfileSite::new("pfreq").await;
        site.add_field("field_langs", "private").await;
        site.redefine(
            "field_langs",
            json!({ "cardinality": -1, "required": true }),
        )
        .await;
        site.redefine("field_town", json!({ "required": true }))
            .await;
        let ada = site.newcomer("pfreq").await;
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        let form = common::form_in(&html, FORM).unwrap();
        // The browser does not refuse it either.
        let at = form.find(r#" name="field_town""#).unwrap();
        let tag = &form[form[..at].rfind('<').unwrap()..];
        let tag = &tag[..tag.find('>').unwrap()];
        assert!(!tag.contains(" required"), "{tag}");
        for (name, value) in [
            ("timezone", "Europe/Rome"),
            ("digest_frequency", "weekly"),
            ("field_town", "Assen"),
        ] {
            let html = save(&site, &ada, &[(name, value)]).await;
            assert!(html.contains(SAVED), "{name}: {html}");
        }
        let zone = account(&site, &ada).await.2;
        assert_eq!(zone.as_deref(), Some("Europe/Rome"));
        let stored = site.stored(&ada).await;
        assert_eq!(stored["digest_frequency"], "weekly");
        assert_eq!(stored["field_town"], "Assen");

        // One that has a value keeps one.
        let html = save(
            &site,
            &ada,
            &[("timezone", "Europe/Paris"), ("field_town", "")],
        )
        .await;
        assert!(!html.contains(SAVED), "{html}");
        let error = error_beside(&html, "field_town").expect("an error beside the field");
        assert!(error.contains("is required"), "{error}");
        let zone = account(&site, &ada).await.2;
        assert_eq!(zone.as_deref(), Some("Europe/Rome"));
        assert_eq!(site.stored(&ada).await, stored);
    });
}

/// The form of the password beside it asks nothing of the profile.
#[test]
fn a_required_field_never_filled_in_does_not_stop_a_new_password() {
    run_test(async {
        let site = ProfileSite::new("pfpass").await;
        site.redefine("field_town", json!({ "required": true }))
            .await;
        let bert = site.newcomer("pfpass").await;
        let hash = async || -> String {
            sqlx::query_scalar("SELECT pass FROM users WHERE id = $1")
                .bind(bert.id)
                .fetch_one(&site.app.db)
                .await
                .unwrap()
        };
        let before = hash().await;
        let new = "another-long-Password-456";
        let (_, _, html) = site
            .submit(
                &bert.cookies,
                PAGE,
                "user_password_change",
                "/user/password",
                &[
                    ("current_password", profile_site::PASSWORD),
                    ("new_password", new),
                    ("confirm_password", new),
                ],
            )
            .await;
        assert!(!html.contains("is required"), "{html}");
        assert_ne!(hash().await, before);
    });
}

/// What describes the input `name` of the form on `html`, in its order: what a screen
/// reader says after its label.
fn described(html: &str, name: &str) -> Vec<String> {
    let form = common::form_in(html, FORM).expect("the profile form");
    let at = form
        .find(&format!(r#" name="{name}""#))
        .unwrap_or_else(|| panic!("no input {name}"));
    let start = form[..at].rfind('<').unwrap();
    let tag = &form[start..start + form[start..].find('>').unwrap()];
    let Some((_, ids)) = tag.split_once(r#"aria-describedby=""#) else {
        return Vec::new();
    };
    let ids = ids.split('"').next().unwrap().split_whitespace();
    ids.map(|id| {
        let marker = format!(r#" id="{id}""#);
        assert_eq!(form.matches(&marker).count(), 1, "{name}: {id}");
        let text = &form[form.find(&marker).unwrap()..];
        let text = &text[text.find('>').unwrap() + 1..];
        text[..text.find('<').unwrap()]
            .trim()
            .replace("&#x27;", "'")
    })
    .collect()
}

const PUBLIC: &str = "Everybody who may see your profile sees this.";
const MEMBERS: &str = "People who are signed in see this.";
const PRIVATE: &str = "Only you and who administers accounts see this.";
/// What a field with a file says besides, whatever its visibility.
const FILE: &str = "The file itself opens for whoever added it, for who manages media and files, \
     and for others only where the site's content shows it.";
const NOTIFICATIONS: &str =
    "Only you and who administers accounts see how you want to be told of things.";

/// Under each field of the site's own a person reads who sees what they type, beside the
/// field's help text and its error, and once who sees how they are told of things.
#[test]
fn the_form_says_who_sees_each_field() {
    run_test(async {
        let site = ProfileSite::new("pfsays").await;
        // One that a site had before the profile stopped taking new ones.
        site.add_field("field_photo", "private").await;
        site.redefine("field_photo", json!({ "field_type": "Media" }))
            .await;
        let ada = site.person("pfsays").await;
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        for (name, says) in [
            ("field_town", PUBLIC),
            ("field_phone", MEMBERS),
            ("field_diary", PRIVATE),
        ] {
            assert_eq!(described(&html, name), [says], "{name}");
        }
        // A field with a help text says both, and who sees it last.
        let photo = described(&html, "field_photo");
        assert_eq!(photo.len(), 2, "{photo:?}");
        assert!(!photo[0].is_empty());
        assert_eq!(
            photo[1],
            format!("Only you and who administers accounts see this on your profile. {FILE}")
        );
        for (to, says) in [
            (
                "public",
                "Everybody who may see your profile sees this on it.",
            ),
            (
                "members",
                "People who are signed in see this on your profile.",
            ),
        ] {
            site.show_to("field_photo", json!(to)).await.unwrap();
            let (_, _, html) = site.get(&ada.cookies, PAGE).await;
            assert_eq!(
                described(&html, "field_photo")[1],
                format!("{says} {FILE}"),
                "{to}"
            );
        }
        assert_eq!(html.matches(NOTIFICATIONS).count(), 1, "{html}");
        for name in ["notify_email", "digest_frequency", "quiet_hours_end"] {
            assert_eq!(described(&html, name), [NOTIFICATIONS], "{name}");
        }
        assert!(html.find(NOTIFICATIONS) < html.find(r#"name="notify_email""#));
        assert_eq!(described(&html, "timezone"), [""; 0], "the account's");

        // Set while the form is open: it still saves, and says it as it is now.
        site.show_to("field_town", json!("private")).await.unwrap();
        let (_, _, html) = site
            .submit_shown(
                &ada.cookies,
                &html,
                FORM,
                PAGE,
                &[("quiet_hours_end", "later"), ("field_town", "Gieten")],
            )
            .await;
        assert_eq!(holds(&html, "field_town").as_deref(), Some("Gieten"));
        assert_eq!(described(&html, "field_town"), [PRIVATE]);
        assert_eq!(described(&html, "field_phone"), [MEMBERS]);
        let end = described(&html, "quiet_hours_end");
        assert_eq!((end.len(), end[0].as_str()), (2, NOTIFICATIONS), "{end:?}");
        assert!(end[1].contains("required format"), "{end:?}");
        assert_eq!(html.matches(NOTIFICATIONS).count(), 1, "{html}");
        let (_, _, html) = site
            .submit_shown(
                &ada.cookies,
                &html,
                FORM,
                PAGE,
                &[("quiet_hours_end", "07:00")],
            )
            .await;
        assert!(html.contains(SAVED), "{html}");
        assert_eq!(site.stored(&ada).await["field_town"], "Gieten");
    });
}

/// A limit of the field's own can only keep it from more, so the sentence says no more
/// than that.
#[test]
fn a_limited_field_says_who_sees_it_at_most() {
    run_test(async {
        let site = ProfileSite::new("pfmost").await;
        let types = site.app.state.content_types();
        for name in ["field_town", "field_phone", "field_diary"] {
            let limit = json!({ "view": true });
            site.within(types.set_field_setting("profile", name, "access", limit))
                .await
                .unwrap();
        }
        let ada = site.person("pfmost").await;
        // Who may see a limited field is given by its own permission.
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT r.id, 'view field profile ' || f FROM roles r, \
               unnest(ARRAY['field_town', 'field_phone', 'field_diary']) f \
             WHERE r.machine_name = 'authenticated' \
             ON CONFLICT DO NOTHING",
        )
        .execute(&site.app.db)
        .await
        .unwrap();
        site.app.state.permissions().invalidate_all();
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        for (name, says) in [
            (
                "field_town",
                "At most everybody who may see your profile sees this.",
            ),
            (
                "field_phone",
                "At most the people who are signed in see this.",
            ),
            ("field_diary", PRIVATE),
        ] {
            assert_eq!(described(&html, name), [says], "{name}");
        }
    });
}

/// A group of controls, of a list of boxes and of a field of several values, names in one
/// attribute who sees it and what is wrong with it, each of them once.
#[test]
fn a_refused_group_says_who_sees_it_beside_its_error() {
    run_test(async {
        let site = ProfileSite::new("pfgroup").await;
        for (name, kind, settings) in [
            (
                "field_days",
                "List",
                json!({ "allowed_values": [{ "key": "mon", "label": "Monday" }] }),
            ),
            ("field_runs", "Integer", json!({})),
        ] {
            let mut settings = settings;
            settings["visibility"] = json!("private");

            site.add_field(name, "private").await;
            let now = json!({ "field_type": kind, "cardinality": -1, "settings": settings });
            site.redefine(name, now).await;
        }
        let ada = site.person("pfgroup").await;
        site.tell(&ada, json!({ "field_days": ["mon"], "field_runs": [3] }))
            .await;
        let group = |html: &str, name: &str| -> Vec<String> {
            let form = common::form_in(html, FORM).expect("the profile form");
            let named = format!(r#"aria-labelledby="label-{name}""#);
            let mut tags = form.split('<').filter(|tag| tag.starts_with("div"));
            let tag = tags
                .find(|tag| tag.contains(r#"role="group""#) && tag.contains(&named))
                .unwrap_or_else(|| panic!("no group {name}: {form}"));
            assert_eq!(tag.matches("aria-describedby").count(), 1, "{tag}");
            let ids = tag.split(r#"aria-describedby=""#).nth(1).unwrap();
            let ids = ids.split('"').next().unwrap().split_whitespace();
            let ids: Vec<String> = ids.map(str::to_string).collect();
            for id in ids.iter().chain([&format!("label-{name}")]) {
                let id = format!(r#" id="{id}""#);
                assert_eq!(form.matches(&id).count(), 1, "{name}: {id}: {form}");
            }
            ids
        };
        for (name, sent, value) in [
            ("field_days", "field_days[]", "wed"),
            ("field_runs", "field_runs[0]", "many"),
        ] {
            let (_, _, html) = site.get(&ada.cookies, PAGE).await;
            let before = group(&html, name);
            assert!(!before.contains(&format!("error-{name}")), "{before:?}");
            let whole = values_of(common::form_in(&html, FORM).unwrap());
            let posted: Vec<(&str, &str)> = whole
                .iter()
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .filter(|(n, _)| !["_token", "_form_build_id", sent].contains(n))
                .chain([(sent, value)])
                .collect();
            let html = post_only(&site, &ada, &html, &posted).await;
            assert!(!html.contains(SAVED), "{html}");
            let mut after = group(&html, name);
            assert_eq!(after.pop(), Some(format!("error-{name}")), "the error last");
            assert_eq!(after, before, "and what it said before");
            assert_eq!(after, [format!("seen-by-{name}")], "who sees it");
        }
    });
}
