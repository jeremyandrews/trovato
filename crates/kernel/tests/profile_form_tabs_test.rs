#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `/user/profile` open in more than one place at once (BG11 part 14): a browser posts
//! every field, and only what the person changed since the form was drawn is saved.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_site.rs"]
mod profile_site;

use axum::body::Body;
use axum::http::Request;
use common::run_test;
use profile_site::{DIARY, PHONE, Person, ProfileSite, TOWN, values_of};
use serde_json::{Value, json};

const PAGE: &str = "/user/profile";
const FORM: &str = "user_profile_form";
const SAVED: &str = "Profile updated successfully.";

/// The person's page, as one tab has it.
async fn tab(site: &ProfileSite, person: &Person) -> String {
    site.get(&person.cookies, PAGE).await.2
}

/// Post the form on `html` as a browser does, every field of it, with `typed` over what
/// it holds; `None` is a box that was unticked.
async fn post(
    site: &ProfileSite,
    person: &Person,
    html: &str,
    typed: &[(&str, Option<&str>)],
) -> String {
    let mut sent = values_of(common::form_in(html, FORM).expect("the profile form"));
    for (name, value) in typed {
        sent.retain(|(n, _)| n != name);
        sent.extend(value.map(|v| ((*name).to_string(), v.to_string())));
    }
    let body: Vec<String> = sent
        .iter()
        .map(|(n, v)| format!("{}={}", urlencoding::encode(n), urlencoding::encode(v)))
        .collect();
    let request = Request::post(PAGE)
        .header("host", &site.site.host)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body.join("&")))
        .unwrap();
    let answer = site
        .app
        .request_with_cookies(request, &person.cookies)
        .await;
    let body = axum::body::to_bytes(answer.into_body(), 16 << 20)
        .await
        .unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

/// Write `fields` into the profile of `person` past every check, as data of an old
/// release has them.
async fn hold(site: &ProfileSite, person: &Person, fields: Value) {
    sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
        .bind(person.profile)
        .bind(fields)
        .execute(&site.app.db)
        .await
        .unwrap();
    site.within(async { site.app.state.items().invalidate(person.profile) })
        .await;
}

/// Let every member lay out a page, on each site of this process.
async fn may_lay_out_pages(site: &ProfileSite) {
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) \
         SELECT id, 'use page builder' FROM roles \
         WHERE machine_name = 'authenticated' ON CONFLICT DO NOTHING",
    )
    .execute(&site.app.db)
    .await
    .unwrap();
    site.app.state.permissions().invalidate_all();
}

async fn display_name(site: &ProfileSite, person: &Person) -> String {
    sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
        .bind(person.id)
        .fetch_one(&site.app.db)
        .await
        .unwrap()
}

#[test]
fn a_form_left_open_puts_no_old_value_back() {
    run_test(async {
        let site = ProfileSite::new("pftabs").await;
        let ada = site.person("pftabs").await;
        let (one, two, three) = (
            tab(&site, &ada).await,
            tab(&site, &ada).await,
            tab(&site, &ada).await,
        );
        let typed = [("field_town", Some("Assen")), ("notify_email", None)];
        let html = post(&site, &ada, &one, &typed).await;
        assert!(html.contains(SAVED), "{html}");
        let html = post(&site, &ada, &two, &[("field_phone", Some("555-0100"))]).await;
        assert!(html.contains(SAVED), "{html}");
        let stored = site.stored(&ada).await;
        assert_eq!(stored["field_town"], "Assen");
        assert_eq!(stored["notify_email"], false);
        assert_eq!(stored["field_phone"], "555-0100");
        assert_eq!(stored["field_diary"], DIARY);

        // Both changed the same field: the later save wins.
        let html = post(&site, &ada, &three, &[("field_town", Some("Gieten"))]).await;
        assert!(html.contains(SAVED), "{html}");
        let stored = site.stored(&ada).await;
        assert_eq!(stored["field_town"], "Gieten");
        assert_eq!(stored["notify_email"], false);
        assert_eq!(stored["field_phone"], "555-0100");
    });
}

/// A form shown again shows what was typed, which is still a change to save, and what was
/// not typed is none.
#[test]
fn a_corrected_form_saves_everything_that_was_typed() {
    run_test(async {
        let site = ProfileSite::new("pfagain").await;
        let ada = site.person("pfagain").await;
        let (one, two) = (tab(&site, &ada).await, tab(&site, &ada).await);
        let html = post(&site, &ada, &two, &[("field_phone", Some("555-0100"))]).await;
        assert!(html.contains(SAVED), "{html}");
        let typed = [
            ("field_town", Some("Assen")),
            ("field_diary", Some("")),
            ("notify_email", None),
            ("timezone", Some("no zone!")),
        ];
        let html = post(&site, &ada, &one, &typed).await;
        assert!(html.contains("valid timezone"), "{html}");
        // Refused once more, for a value of the profile.
        let typed = [
            ("timezone", Some("Europe/Rome")),
            ("quiet_hours_start", Some("late")),
        ];
        let html = post(&site, &ada, &html, &typed).await;
        assert!(!html.contains(SAVED), "{html}");
        let stored = site.stored(&ada).await;
        assert_eq!(stored["field_town"], TOWN);
        let html = post(&site, &ada, &html, &[("quiet_hours_start", Some("22:30"))]).await;
        assert!(html.contains(SAVED), "{html}");
        let stored = site.stored(&ada).await;
        assert_eq!(stored["field_town"], "Assen");
        assert!(stored["field_diary"].as_str().is_none_or(str::is_empty));
        assert_eq!(stored["notify_email"], false);
        assert_eq!(stored["quiet_hours_start"], "22:30");
        assert_eq!(stored["field_phone"], "555-0100", "of the other tab");
    });
}

/// A form the release before drew says nothing of what it showed: it is read as it was,
/// against what is stored.
#[test]
fn a_form_that_does_not_say_what_it_showed_is_read_as_before() {
    run_test(async {
        let site = ProfileSite::new("pfbefore").await;
        let ada = site.person("pfbefore").await;
        let html = tab(&site, &ada).await;
        let form = common::form_in(&html, FORM).unwrap();
        let told = sqlx::query(
            "UPDATE form_state_cache SET state = state - 'extra' WHERE form_build_id = $1",
        )
        .bind(common::input_value_in(form, "_form_build_id").unwrap())
        .execute(&site.app.db)
        .await
        .unwrap();
        assert_eq!(told.rows_affected(), 1);
        let typed = [
            ("field_town", Some("Assen")),
            ("timezone", Some("no zone!")),
        ];
        let html = post(&site, &ada, &html, &typed).await;
        assert!(html.contains("valid timezone"), "{html}");
        let html = post(&site, &ada, &html, &[("timezone", Some("Europe/Rome"))]).await;
        assert!(html.contains(SAVED), "{html}");
        let stored = site.stored(&ada).await;
        assert_eq!(stored["field_town"], "Assen");
        assert_eq!(stored["field_phone"], PHONE);
    });
}

/// Every kind of field, open in a tab while another save changes it, and posted as it
/// was shown.
#[test]
fn no_kind_of_field_is_put_back() {
    run_test(async {
        let site = ProfileSite::new("pfkinds").await;
        let choices = json!({ "visibility": "private", "allowed_values": [
            { "key": "mon", "label": "Monday" }, { "key": "tue", "label": "Tuesday" },
            { "key": "wed", "label": "Wednesday" }] });
        let run = |at: &str| json!({ "sections": [{ "type": "run", "weight": 0, "data": { "where": at } }] });
        let layout = |title: &str| json!({ "root": { "title": title }, "content": [] });
        let kinds = [
            (
                "field_a_site",
                json!({ "field_type": "Link" }),
                json!({ "uri": "https://example.org", "title": "Mine", "new_tab": true }),
                json!({ "uri": "https://example.com", "title": "Ours" }),
            ),
            (
                "field_when",
                json!({ "field_type": "DateTime" }),
                json!({ "value": "2026-12-01T22:00", "zone": "America/New_York",
                    "utc": "2026-12-02T03:00:00Z" }),
                json!({ "value": "2026-12-03T08:00", "zone": "Europe/Rome",
                    "utc": "2026-12-03T07:00:00Z" }),
            ),
            (
                "field_about",
                json!({ "field_type": "TextLong" }),
                json!({ "value": "\nRuns\r\nand walks.", "format": "plain_text" }),
                json!({ "value": "Walks.", "format": "plain_text" }),
            ),
            (
                "field_days",
                json!({ "field_type": "List", "cardinality": -1,
                "settings": choices.clone() }),
                json!(["wed", "mon"]),
                json!(["tue"]),
            ),
            (
                "field_day",
                json!({ "field_type": "List", "settings": choices.clone() }),
                json!("mon"),
                json!("tue"),
            ),
            (
                "field_shoes",
                json!({ "field_type": "Integer" }),
                json!(3),
                json!(4),
            ),
            (
                "field_height",
                json!({ "field_type": "Float" }),
                json!(1.75),
                json!(1.8),
            ),
            (
                "field_since",
                json!({ "field_type": "Date" }),
                json!("2020-02-02"),
                json!("2021-01-01"),
            ),
            (
                "field_races",
                json!({ "cardinality": -1 }),
                json!(["Rotterdam", "Assen"]),
                json!(["Rome"]),
            ),
            (
                "field_fast",
                json!({ "field_type": "Boolean" }),
                json!(true),
                json!(false),
            ),
            (
                "field_runs",
                json!({
                    "field_type": { "Compound": { "allowed_types": ["run"], "min_items": null,
                        "max_items": null } },
                    "settings": { "visibility": "private", "section_types": [{
                        "machine_name": "run", "label": "Run", "fields": [{ "field_name": "where",
                            "field_type": { "Text": { "max_length": null } }, "label": "Where" }] }] },
                }),
                run("Assen"),
                run("Gieten"),
            ),
            (
                "field_layout",
                json!({ "field_type": "PageBuilder" }),
                layout("Mine"),
                layout("Ours"),
            ),
        ];
        for (name, kind, _, _) in &kinds {
            site.add_field(name, "private").await;
            site.redefine(name, kind.clone()).await;
        }
        let ada = site.person("pfkinds").await;
        may_lay_out_pages(&site).await;
        let of = |which: fn(&(Value, Value)) -> &Value| -> Value {
            let all = kinds.iter().map(|(name, _, first, then)| {
                let pair = (first.clone(), then.clone());
                ((*name).to_string(), which(&pair).clone())
            });
            Value::Object(all.collect())
        };
        let (first, then) = (of(|p| &p.0), of(|p| &p.1));
        let nothing = Value::Object(
            kinds
                .iter()
                .map(|(name, ..)| ((*name).to_string(), Value::Null))
                .collect(),
        );
        for (shown, meanwhile, by) in [
            (&first, &then, "One"),
            (&then, &first, "Two"),
            (&first, &nothing, "Three"),
            (&nothing, &first, "Four"),
        ] {
            hold(&site, &ada, shown.clone()).await;
            let html = tab(&site, &ada).await;
            hold(&site, &ada, meanwhile.clone()).await;
            let before = site.stored(&ada).await;
            let html = post(&site, &ada, &html, &[("display_name", Some(by))]).await;
            assert!(html.contains(SAVED), "{by}: {html}");
            assert_eq!(site.stored(&ada).await, before, "{by}");
            assert_eq!(display_name(&site, &ada).await, by);
        }
    });
}

/// A value in a shape the form cannot show is shown as nothing. Nobody typed that, so it
/// stays, and a required one is not asked for.
#[test]
fn a_value_in_an_old_shape_stays_when_nobody_touched_it() {
    run_test(async {
        let site = ProfileSite::new("pfshape").await;
        for (name, kind) in [("field_site", "Link"), ("field_when", "DateTime")] {
            site.add_field(name, "private").await;
            site.redefine(name, json!({ "field_type": kind, "required": true }))
                .await;
        }
        let ada = site.person("pfshape").await;
        let old = json!({
            "field_site": [{ "uri": "https://example.org", "title": "Mine" }],
            "field_when": "2026-12-01T22:00:00Z",
        });
        hold(&site, &ada, old).await;
        let before = site.stored(&ada).await;
        let html = tab(&site, &ada).await;
        let html = post(&site, &ada, &html, &[("display_name", Some("Ada"))]).await;
        assert!(html.contains(SAVED), "{html}");
        assert_eq!(display_name(&site, &ada).await, "Ada");
        assert_eq!(site.stored(&ada).await, before);

        // And one who types something else in it changes it.
        let typed = [("field_site", Some("https://example.com"))];
        let html = tab(&site, &ada).await;
        let html = post(&site, &ada, &html, &typed).await;
        assert!(html.contains(SAVED), "{html}");
        let stored = site.stored(&ada).await;
        assert_eq!(stored["field_site"]["uri"], "https://example.com");
        assert_eq!(stored["field_when"], before["field_when"]);
    });
}

/// A field that is opened to the person between the form and its answer is shown again as
/// it is stored: a box, a list and a text nobody was offered were not emptied. What was on
/// the form is shown as it was typed.
#[test]
fn a_field_that_opens_meanwhile_is_shown_again_as_it_is_stored() {
    run_test(async {
        let site = ProfileSite::new("pfopens").await;
        let days = json!({ "allowed_values": [{ "key": "mon", "label": "Monday" },
            { "key": "tue", "label": "Tuesday" }] });
        let kinds = [
            ("field_fast", json!({ "field_type": "Boolean" }), json!({})),
            (
                "field_days",
                json!({ "field_type": "List", "cardinality": -1 }),
                days,
            ),
            ("field_races", json!({ "cardinality": -1 }), json!({})),
        ];
        let with = |patch: &Value, settings: &Value, closed: bool| {
            let mut patch = patch.clone();
            patch["settings"] = settings.clone();
            patch["settings"]["visibility"] = json!("private");
            if closed {
                patch["settings"]["access"] = json!({ "edit": true });
            }
            patch
        };
        for (name, patch, settings) in &kinds {
            site.add_field(name, "private").await;
            site.redefine(name, with(patch, settings, true)).await;
        }
        let ada = site.person("pfopens").await;
        let held = json!({ "field_fast": true, "field_days": ["tue", "mon"],
            "field_races": ["Assen", "Rome"] });
        hold(&site, &ada, held).await;
        let before = site.stored(&ada).await;
        let html = tab(&site, &ada).await;
        for (name, patch, settings) in &kinds {
            site.redefine(name, with(patch, settings, false)).await;
        }
        let typed = [
            ("timezone", Some("no zone!")),
            ("field_town", Some("Assen")),
            ("notify_email", None),
        ];
        let html = post(&site, &ada, &html, &typed).await;
        assert!(html.contains("valid timezone"), "{html}");
        let html = post(&site, &ada, &html, &[("timezone", Some("Europe/Rome"))]).await;
        assert!(html.contains(SAVED), "{html}");
        let stored = site.stored(&ada).await;
        for (name, ..) in &kinds {
            assert_eq!(stored[name], before[name], "{name}");
        }
        assert_eq!(stored["field_town"], "Assen");
        assert_eq!(stored["notify_email"], false);
    });
}

/// A value the input of its field cannot hold is posted as nothing, and a moment at a
/// whole minute without its seconds: nobody typed that either.
#[test]
fn a_value_its_input_cannot_hold_is_no_change() {
    run_test(async {
        let site = ProfileSite::new("pfinput").await;
        let when =
            |value: &str, utc: &str| json!({ "value": value, "zone": "Europe/Rome", "utc": utc });
        let kinds = [
            ("field_shoes", "Integer", json!("abc"), json!(4)),
            ("field_height", "Float", json!("1,75"), json!(1.8)),
            (
                "field_since",
                "Date",
                json!("12 May 2020"),
                json!("2021-01-01"),
            ),
            (
                "field_when",
                "DateTime",
                when("2026-12-01T22:00:00", "2026-12-01T21:00:00Z"),
                when("2026-12-03T08:00", "2026-12-03T07:00:00Z"),
            ),
            (
                "field_mail",
                "Email",
                json!(" ada@example.org "),
                json!("ada@example.com"),
            ),
        ];
        for (name, kind, ..) in &kinds {
            site.add_field(name, "private").await;
        }
        let ada = site.person("pfinput").await;
        let mut who = 0;
        for required in [false, true] {
            for (name, kind, ..) in &kinds {
                site.redefine(name, json!({ "field_type": kind, "required": required }))
                    .await;
            }
            for changed in [false, true] {
                who += 1;
                let by = format!("Ada {who}");
                let all = |changed: bool| {
                    let of = |(name, _, old, new): &(&str, &str, Value, Value)| {
                        ((*name).to_string(), if changed { new } else { old }.clone())
                    };
                    Value::Object(kinds.iter().map(of).collect())
                };
                hold(&site, &ada, all(false)).await;
                let html = tab(&site, &ada).await;
                hold(&site, &ada, all(changed)).await;
                let before = site.stored(&ada).await;
                let html = post(&site, &ada, &html, &[("display_name", Some(&by))]).await;
                let what = format!("required: {required}, changed meanwhile: {changed}");
                assert!(html.contains(SAVED), "{what}: {html}");
                assert_eq!(site.stored(&ada).await, before, "{what}");
                assert_eq!(display_name(&site, &ada).await, by, "{what}");
            }
        }

        // Emptied by the person, such a value is taken away.
        for (name, kind, ..) in &kinds {
            site.redefine(name, json!({ "field_type": kind, "required": false }))
                .await;
        }
        hold(&site, &ada, json!({ "field_shoes": 42 })).await;
        let html = tab(&site, &ada).await;
        let html = post(&site, &ada, &html, &[("field_shoes", Some(""))]).await;
        assert!(html.contains(SAVED), "{html}");
        assert!(site.stored(&ada).await["field_shoes"].is_null());
    });
}

/// A laid out page with no component on it still has what its settings say.
#[test]
fn the_settings_of_a_page_without_content_are_saved() {
    run_test(async {
        let site = ProfileSite::new("pfroot").await;
        site.add_field("field_layout", "private").await;
        site.redefine("field_layout", json!({ "field_type": "PageBuilder" }))
            .await;
        let ada = site.person("pfroot").await;
        may_lay_out_pages(&site).await;
        let titled =
            |title: &str| json!({ "root": { "props": { "title": title } }, "content": [] });
        hold(&site, &ada, json!({ "field_layout": titled("Mine") })).await;
        for now in [
            titled("Ours"),
            json!({ "root": { "title": "" }, "content": [] }),
        ] {
            let html = tab(&site, &ada).await;
            let typed = [("field_layout", Some(&*now.to_string()))];
            let html = post(&site, &ada, &html, &typed).await;
            assert!(html.contains(SAVED), "{html}");
            assert_eq!(site.stored(&ada).await["field_layout"], now);
        }
    });
}

/// A field whose condition the other tab changed is saved by the tab that showed it.
#[test]
fn a_field_shown_on_a_condition_is_saved_as_the_form_had_it() {
    run_test(async {
        let site = ProfileSite::new("pfcond").await;
        site.redefine(
            "field_phone",
            json!({ "settings": { "visibility": "members",
                "visible_when": { "field": "field_town", "equals": TOWN } } }),
        )
        .await;
        let ada = site.person("pfcond").await;
        let (one, two) = (tab(&site, &ada).await, tab(&site, &ada).await);
        post(&site, &ada, &one, &[("field_town", Some("Assen"))]).await;
        let html = post(&site, &ada, &two, &[("field_phone", Some("555-0100"))]).await;
        assert!(html.contains(SAVED), "{html}");
        let stored = site.stored(&ada).await;
        assert_eq!(stored["field_town"], "Assen");
        assert_eq!(stored["field_phone"], "555-0100");
    });
}

/// A field that was closed to the person while they had the form open: emptying it is
/// refused as changing it is, and never comes back under a message that it was saved.
#[test]
fn emptying_a_field_that_was_closed_meanwhile_is_refused() {
    run_test(async {
        let site = ProfileSite::new("pfclosed").await;
        site.add_field("field_shoes", "public").await;
        let ada = site.person("pfclosed").await;
        hold(&site, &ada, json!({ "field_shoes": 42 })).await;
        // An emptied number is no value at all, an emptied text an empty one.
        for (field, typed) in [
            ("field_shoes", ""),
            ("field_shoes", "43"),
            ("field_town", ""),
            ("field_town", "Assen"),
        ] {
            let kind = match field {
                "field_shoes" => json!("Integer"),
                _ => json!({ "Text": { "max_length": null } }),
            };
            let settings = |access: Value| {
                json!({ "field_type": kind,
                    "settings": { "visibility": "public", "access": access } })
            };
            site.redefine(field, settings(json!({}))).await;
            let html = tab(&site, &ada).await;
            site.redefine(field, settings(json!({ "edit": true })))
                .await;
            let typed = [(field, Some(typed)), ("display_name", Some("Ada"))];
            let html = post(&site, &ada, &html, &typed).await;
            assert!(!html.contains(SAVED), "{typed:?}: {html}");
            assert!(html.contains(field), "{typed:?}: {html}");
            let stored = site.stored(&ada).await;
            assert_eq!(stored["field_shoes"], 42, "{typed:?}");
            assert_eq!(stored["field_town"], TOWN, "{typed:?}");
            assert_eq!(display_name(&site, &ada).await, "");
        }
    });
}
