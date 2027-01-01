#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What the form of `/user/profile` says beside each field of who sees it, and what it
//! does with a value refused in the account or in the profile: nothing is changed, and
//! all that was typed is shown again; and that a field nobody ever filled in refuses nothing
//! (BG11 part 14). A save is in `profile_form_test`.
//!
//! Requires Postgres and Redis, and the plugins of `scripts/ci-build-plugins.sh`.

mod common;
#[path = "common/profile_form.rs"]
mod form;
#[path = "common/profile_site.rs"]
mod profile_site;

use common::run_test;
use form::{FORM, PAGE, SAVED, account, error_beside, holds, post_only, save};
use profile_site::{DIARY, ProfileSite, TOWN, values_of};
use serde_json::{Value, json};
use uuid::Uuid;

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

/// A refused form leaves an empty place after the last value typed, as any item's form
/// does: with no script it is the one way to another value.
#[test]
fn a_refused_form_leaves_a_place_after_the_last_value_typed() {
    run_test(async {
        let site = ProfileSite::new("pfplace").await;
        site.add_field("field_langs", "private").await;
        site.redefine("field_langs", json!({ "cardinality": -1 }))
            .await;
        let ada = site.person("pfplace").await;
        let html = save(
            &site,
            &ada,
            &[("field_langs[0]", "Dutch"), ("quiet_hours_end", "later")],
        )
        .await;
        assert!(!html.contains(SAVED), "{html}");
        assert_eq!(holds(&html, "field_langs[0]").as_deref(), Some("Dutch"));
        assert_eq!(holds(&html, "field_langs[1]").as_deref(), Some(""));
        assert_eq!(holds(&html, "field_langs[2]"), None);
    });
}

/// A form shown again after a post without the fields of the profile shows them as they
/// are stored: with the one that a stored value opens, which nobody could reach without a
/// script otherwise.
#[test]
fn a_form_shown_again_opens_the_fields_a_stored_value_opens() {
    run_test(async {
        let site = ProfileSite::new("pfexpired").await;
        site.add_field("field_runs", "private").await;
        site.redefine("field_runs", json!({ "field_type": "Boolean" }))
            .await;
        for (field, when, equals) in [
            ("field_phone", "field_town", TOWN),
            ("field_diary", "field_runs", "1"),
        ] {
            site.redefine(
                field,
                json!({ "settings": { "visibility": "private",
                    "visible_when": { "field": when, "equals": equals } } }),
            )
            .await;
        }
        let ada = site.person("pfexpired").await;
        site.tell(&ada, json!({ "field_runs": true })).await;
        let open = |html: &str| {
            ["field_town", "field_runs"].map(|when| {
                let condition = format!("data-visible-when-field=\"{when}\"");
                let at = html
                    .find(&condition)
                    .unwrap_or_else(|| panic!("{when}: {html}"));
                let tag = &html[html[..at].rfind('<').unwrap()..];
                !tag[..tag.find('>').unwrap()].contains("hidden=")
            })
        };
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        assert_eq!(open(&html), [true, true], "a new form: {html}");
        let mail = format!("{}@example.com", ada.name);
        let refused = [
            ("name", &*ada.name),
            ("mail", &mail),
            ("timezone", "no zone!"),
        ];
        let again = post_only(&site, &ada, &html, &refused).await;
        assert!(again.contains("valid timezone"), "{again}");
        assert_eq!(open(&again), [true, true], "shown again: {again}");
        // What was typed in decides, where it was.
        let typed = [&refused[..], &[("field_town", "Assen")]].concat();
        let again = post_only(&site, &ada, &again, &typed).await;
        assert!(again.contains("valid timezone"), "{again}");
        assert_eq!(open(&again), [false, true], "Assen: {again}");
        // A box that was there and is not ticked.
        let typed = [&refused[..], &[("_shown_field_runs", "1")]].concat();
        let again = post_only(&site, &ada, &again, &typed).await;
        assert!(again.contains("valid timezone"), "{again}");
        assert_eq!(open(&again), [true, false], "not ticked: {again}");
    });
}

/// A Media field a site had before is one list of what there is to choose, by name: this
/// form finds no media and takes no file, so it offers neither.
#[test]
fn an_old_media_field_is_a_list_to_choose_from() {
    run_test(async {
        let site = ProfileSite::new("pfphoto").await;
        site.add_field("field_photo", "private").await;
        site.redefine("field_photo", json!({ "field_type": "Media" }))
            .await;
        let ada = site.person("pfphoto").await;
        let other = site.person("pfphotob").await;
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, kind) \
             VALUES ('pfphoto', 'Photo', 'core', 'media')",
        )
        .execute(&site.app.db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings, kind) \
             SELECT $1, type, label, plugin, settings, kind FROM item_type WHERE type = 'pfphoto'",
        )
        .bind(site.site.tenant)
        .execute(&site.app.db)
        .await
        .unwrap();
        let types = site.app.state.content_types();
        let read = types.reload_site(site.site.tenant);
        site.within(read).await.unwrap();
        let picture = async |title: &str, by: Uuid| -> Uuid {
            sqlx::query_scalar(
                "INSERT INTO item (id, type, kind, title, author_id, status, created, changed, \
                                   fields, item_group_id, stage_id, tenant_id) \
                 SELECT i, 'pfphoto', 5, $1, $2, 1, 1, 1, '{\"decorative\": true}', i, $3, $4 \
                 FROM gen_random_uuid() i RETURNING id",
            )
            .bind(title)
            .bind(by)
            .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
            .bind(site.site.tenant)
            .fetch_one(&site.app.db)
            .await
            .unwrap()
        };
        let mine = picture("My own picture", ada.id).await;
        picture("Of somebody else", other.id).await;
        let drawn = |html: &str| {
            let form = common::form_in(html, FORM).expect("the profile form");
            let option = format!(r#"<option value="{mine}""#);
            assert_eq!(form.matches(&option).count(), 1, "{form}");
            assert!(form.contains("My own picture"), "{form}");
            assert!(!form.contains("Of somebody else"), "{form}");
            for part in ["Find media", r#"type="file""#, "Show older"] {
                assert!(!form.contains(part), "{part}: {form}");
            }
        };
        let (_, _, html) = site.get(&ada.cookies, PAGE).await;
        drawn(&html);
        let id = mine.to_string();
        let html = save(
            &site,
            &ada,
            &[("field_photo", &id), ("quiet_hours_end", "later")],
        )
        .await;
        drawn(&html);
        assert_eq!(holds(&html, "field_photo"), Some(id.clone()), "as chosen");
        let html = save(&site, &ada, &[("field_photo", &id)]).await;
        assert!(html.contains(SAVED), "{html}");
        drawn(&html);
        assert_eq!(site.stored(&ada).await["field_photo"], json!(id));
    });
}
