#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `/user/profile` holds a person's account and their profile in one form, saved as
//! one (BG11 part 14): what a save writes and what it leaves, and what a plugin hears of
//! it. A refused one is in `profile_form_refused_test`.
//!
//! Requires Postgres and Redis, and the plugins of `scripts/ci-build-plugins.sh`.

mod common;
#[path = "common/profile_form.rs"]
mod form;
#[path = "common/profile_site.rs"]
mod profile_site;
#[path = "common/profiles.rs"]
mod profiles;

use common::run_test;
use form::{FORM, PAGE, SAVED, account, holds, post_only, save, text};
use profile_site::{DIARY, PHONE, ProfileSite, TOWN, values_of};
use serde_json::{Value, json};
use uuid::Uuid;

#[test]
fn the_form_holds_the_account_and_the_profile() {
    run_test(async {
        let site = ProfileSite::shared("pform").await;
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
        let site = ProfileSite::shared("pfsave").await;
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

/// A form writes the fields it showed and no other: one added while it was open, one
/// the person may not edit, whatever the post names.
#[test]
fn a_save_leaves_alone_what_the_form_did_not_show() {
    run_test(async {
        let site = ProfileSite::shared("pfopen").await;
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
        let site = ProfileSite::shared_plain("pfname").await;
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
        let site = ProfileSite::shared("pfmany").await;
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

/// A program that posts the account's elements, as it did before the form held the
/// profile, changes nothing of the profile; one that posts a field changes that field.
#[test]
fn what_is_not_posted_of_the_profile_stays_as_it_is() {
    run_test(async {
        let site = ProfileSite::shared("pfpart").await;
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
        let site = ProfileSite::shared("pftwo").await;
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
        // Lets go once both wait at the account, with their decisions taken: one for this
        // transaction, and one for it too or for its turn at the row behind the first. An
        // index another test builds concurrently waits for a virtual id, and is neither.
        let let_go = async {
            let hangs = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let waiting: i64 = sqlx::query_scalar(
                    "WITH first AS (SELECT waits.pid FROM pg_locks held JOIN pg_locks waits \
                       ON waits.transactionid = held.transactionid AND NOT waits.granted \
                       WHERE held.pid = $1 AND held.granted) \
                     SELECT count(DISTINCT pid) FROM pg_locks \
                     WHERE NOT granted AND (pid IN (SELECT pid FROM first) \
                       OR locktype IN ('transactionid', 'tuple') \
                         AND pg_blocking_pids(pid) && (SELECT array_agg(pid) FROM first))",
                )
                .bind(held)
                .fetch_one(db)
                .await
                .unwrap();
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
        let site = ProfileSite::shared("pfbits").await;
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

/// A form the release before drew held the account alone: whatever is posted with it,
/// the profile stays as it is.
#[test]
fn a_form_from_before_the_profile_was_on_it_leaves_it() {
    run_test(async {
        let site = ProfileSite::shared("pfold").await;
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
