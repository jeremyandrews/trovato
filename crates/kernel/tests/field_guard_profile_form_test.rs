#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B663 for what a person saves (BG11 part 14): while an enabled plugin that guards fields
//! is missing or fails to answer, a person still changes their account on `/user/profile`,
//! and nothing of their profile is lost.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "field_guard_site/mod.rs"]
mod field_guard_site;
#[path = "field_guard_site/profiles.rs"]
mod guarded_profiles;
#[path = "common/profile_site.rs"]
mod people_forms;

use axum::body::Body;
use axum::http::{Request, header};
use common::{TestApp, run_test};
use field_guard_site::{OPEN, PRIVATE, SECRET, holds_no_field, page};
use guarded_profiles::{
    FLAG, Guard, PROFILE_FORM, PROFILE_PAGE, TOWN, guard_is, guard_traps_at_z, person,
    profile_site, stored,
};
use serde_json::json;
use uuid::Uuid;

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

/// A form drawn while the guard fails has no field of the profile. Posted once it is back,
/// and shown again for something of the account, it shows the fields as they are stored:
/// nobody unticked a box they never saw.
#[test]
fn a_field_that_was_not_on_the_form_is_shown_as_it_is_stored() {
    run_test(async {
        let (site, mut app) = profile_site("b663_unseen").await;
        let to = (PROFILE_FORM, PROFILE_PAGE);
        let (id, profile, _, cookies) = person(&app, "unseen").await;
        sqlx::query("UPDATE item SET fields = fields || '{\"notify_email\": true}' WHERE id = $1")
            .bind(profile)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(profile);
        let before = stored(&app, profile).await;
        app = Box::pin(guard_is(&site, app, Guard::Traps)).await;
        let html = page(&app, PROFILE_PAGE, &cookies).await;
        assert_eq!(held(&html, FLAG), None, "the control");
        app = Box::pin(guard_is(&site, app, Guard::Whole)).await;
        let typed = [("display_name", "Ada"), ("timezone", "no zone!")];
        let said = post_form(&app, &cookies, &html, to, &typed).await;
        assert!(said.contains("valid timezone"), "{said}");
        assert_eq!(held(&said, FLAG).as_deref(), Some("1"), "{said}");
        assert_eq!(held(&said, "notify_email").as_deref(), Some("1"), "{said}");
        let typed = [("timezone", "Europe/Amsterdam")];
        let said = post_form(&app, &cookies, &said, to, &typed).await;
        assert!(said.contains("Profile updated successfully."), "{said}");
        assert_eq!(stored(&app, profile).await, before);
        let name: String = sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(name, "Ada");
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
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks held JOIN pg_locks waits \
                     ON waits.transactionid = held.transactionid AND NOT waits.granted \
                     WHERE held.pid = $1 AND held.granted)",
                )
                .bind(held_by)
                .fetch_one(site.pool())
                .await
                .unwrap();
                if waiting {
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
