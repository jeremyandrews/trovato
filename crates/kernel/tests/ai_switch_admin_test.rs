#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The AI switch in the browser (B409b): `/admin/system/ai`, the banner every
//! admin page carries while any AI is off, and the AI controls a visitor or
//! editor is no longer shown while their feature is off.
//!
//! Every test here changes the site wide `ai_switch` setting, so they take one
//! lock and restore the row they found, and delete the audit entries they
//! wrote, before letting go of it.
//!
//! Requires Postgres and Redis (the shared `TestApp`); the assist button test
//! also needs `trovato_ai.wasm` built into `plugins/trovato_ai/`
//! (`./scripts/ci-build-plugins.sh`).

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::models::SiteConfig;
use trovato_kernel::models::tile::CreateTile;
use trovato_kernel::services::ai_switch::{AiFeature, AiLevel};

/// The switch is site wide: this file serializes its own tests, the turn held
/// across processes, and shared by every test file that changes the AI settings
/// (`SiteLock` "ai_settings").
static SERIAL: common::SiteLock = common::SiteLock::new("ai_settings");

const PAGE: &str = "/admin/system/ai";

/// Every feature with the name its form and the command line use.
const FEATURES: [(AiFeature, &str); 5] = [
    (AiFeature::VisitorChat, "visitor_chat"),
    (AiFeature::Assistant, "assistant"),
    (AiFeature::Generation, "generation"),
    (AiFeature::Search, "search"),
    (AiFeature::ExternalAgents, "external_agents"),
];

/// Take the file's lock, and restore the `ai_switch` row and remove every
/// audit entry naming `actor` when the test ends.
async fn own_the_switch(app: &TestApp, actor: &str) {
    SERIAL.hold().await;
    let old = SiteConfig::get(&app.db, "ai_switch").await.unwrap();
    let db = app.db.clone();
    let pattern = format!("%{actor}%");
    common::defer_cleanup(move || async move {
        if let Some(value) = old {
            SiteConfig::set(&db, "ai_switch", value).await.unwrap();
        } else {
            SiteConfig::delete(&db, "ai_switch").await.unwrap();
        }
        sqlx::query(
            "DELETE FROM system_log WHERE log_type = 'ai_switch' AND context->>'changed_by' LIKE $1",
        )
        .bind(pattern)
        .execute(&db)
        .await
        .unwrap();
    });
    // Start from everything on, whatever the row held.
    SiteConfig::set(&app.db, "ai_switch", serde_json::json!({}))
        .await
        .unwrap();
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8_000_000)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn get(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// POST a urlencoded body and return the status, the `Location` and the body.
async fn post(
    app: &TestApp,
    cookies: &str,
    path: &str,
    body: String,
) -> (StatusCode, Option<String>, String) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (status, location, body_string(response).await)
}

fn enc(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}

/// Submit the form `form_id` found on `html` to `action` with `fields` added.
async fn submit(
    app: &TestApp,
    cookies: &str,
    html: &str,
    form_id: &str,
    action: &str,
    fields: &[(&str, &str)],
) -> (StatusCode, Option<String>, String) {
    let mut body = common::form_fields(html, form_id);
    for (k, v) in fields {
        body.push_str(&format!("&{}={}", enc(k), enc(v)));
    }
    post(app, cookies, action, body).await
}

/// The stored site setting.
async fn stored(app: &TestApp) -> serde_json::Value {
    SiteConfig::get(&app.db, "ai_switch")
        .await
        .unwrap()
        .unwrap_or_default()
}

/// The newest audit entry naming `actor`.
async fn last_audit(app: &TestApp, actor: &str) -> serde_json::Value {
    sqlx::query_scalar(
        "SELECT context FROM system_log WHERE log_type = 'ai_switch' \
         AND context->>'changed_by' LIKE $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(format!("%{actor}%"))
    .fetch_one(&app.db)
    .await
    .expect("an audit entry for the change")
}

/// The keys every switch change records, from the command line or the page.
fn assert_cli_shape(entry: &serde_json::Value) {
    let mut keys: Vec<&str> = entry
        .as_object()
        .expect("the context is an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "changed_at",
            "changed_by",
            "emergency_off",
            "feature",
            "features_off",
            "level",
            "off",
            "reason"
        ],
        "the page writes the entry the command line writes: {entry}"
    );
}

/// A user holding the AI admin permission, and their cookies.
async fn ai_admin(app: &TestApp, prefix: &str) -> (String, String) {
    let name = common::username(prefix);
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    common::grant_via_role(app, id, &["configure ai", "access administration pages"]).await;
    let cookies = app.login(&name, "test-password-123").await;
    (name, cookies)
}

// =============================================================================
// The page
// =============================================================================

/// Turning all AI off takes a reason and a confirmation, writes the audit
/// entry the command line writes, and the page then offers to turn it back on
/// with the stored reason shown.
#[test]
fn an_admin_turns_all_ai_off_with_a_reason_and_back_on() {
    run_test(async {
        let app = shared_app().await;
        let (name, cookies) = ai_admin(app, "aisw_emerg").await;
        own_the_switch(app, &name).await;

        let (status, html) = get(app, &cookies, PAGE).await;
        assert_eq!(status, StatusCode::OK, "{html:.400}");
        assert!(
            html.contains("Turn off all AI"),
            "the page offers to turn AI off"
        );

        // An empty reason is refused beside the field, and nothing changes.
        let (status, _, html) = submit(
            app,
            &cookies,
            &html,
            "ai_switch_off_form",
            "/admin/system/ai/off",
            &[("reason", "   ")],
        )
        .await;
        assert_ne!(status, StatusCode::SEE_OTHER);
        assert!(
            html.contains("id=\"reason-error\"") && html.contains("aria-invalid=\"true\""),
            "the error is tied to the reason field: {html:.2000}"
        );
        assert!(html.contains("Say why AI is being turned off."));
        assert_eq!(app.state.ai_providers().ai_status().await.state, "on");

        // A reason leads to a confirmation step, which changes nothing yet.
        let (_, html) = get(app, &cookies, PAGE).await;
        let reason = format!("Provider incident {name}");
        let (status, _, confirm) = submit(
            app,
            &cookies,
            &html,
            "ai_switch_off_form",
            "/admin/system/ai/off",
            &[("reason", &reason)],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{confirm:.400}");
        assert!(
            confirm.contains(&reason),
            "the confirmation repeats the reason"
        );
        assert!(common::form_in(&confirm, "ai_switch_confirm_form").is_some());
        assert_eq!(app.state.ai_providers().ai_status().await.state, "on");

        // Confirming turns everything off.
        let (status, location, _) = submit(
            app,
            &cookies,
            &confirm,
            "ai_switch_confirm_form",
            "/admin/system/ai/off/confirm",
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location.as_deref(), Some(PAGE));
        let status = app.state.ai_providers().ai_status().await;
        assert_eq!(status.state, "off");
        let refusal = status.features[&AiFeature::Generation]
            .refusal
            .as_ref()
            .expect("a refusal");
        assert_eq!(refusal.level, AiLevel::Emergency);
        assert_eq!(refusal.reason, reason);
        let row = stored(app).await;
        assert_eq!(row["emergency_off"], true);
        assert!(row["changed_by"].as_str().unwrap().contains(&name));

        let entry = last_audit(app, &name).await;
        assert_cli_shape(&entry);
        assert_eq!(entry["level"], "emergency");
        assert_eq!(entry["off"], true);
        assert_eq!(entry["reason"], reason.as_str());
        assert_eq!(entry["emergency_off"], true);

        // The page now offers to turn it back on, showing why it is off, and
        // lists the change among its recent entries.
        let (_, html) = get(app, &cookies, PAGE).await;
        assert!(common::form_in(&html, "ai_switch_on_form").is_some());
        assert!(common::form_in(&html, "ai_switch_off_form").is_none());
        assert!(html.contains("Turn AI back on"));
        assert!(html.contains(&reason));

        let (status, location, _) = submit(
            app,
            &cookies,
            &html,
            "ai_switch_on_form",
            "/admin/system/ai/on",
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location.as_deref(), Some(PAGE));
        assert_eq!(app.state.ai_providers().ai_status().await.state, "on");
        let entry = last_audit(app, &name).await;
        assert_cli_shape(&entry);
        assert_eq!(entry["level"], "emergency");
        assert_eq!(entry["off"], false);
        assert_eq!(entry["emergency_off"], false);
    });
}

/// Each feature turns off, with a reason, and back on, alone.
#[test]
fn an_admin_toggles_each_feature() {
    run_test(async {
        let app = shared_app().await;
        let (name, cookies) = ai_admin(app, "aisw_feat").await;
        own_the_switch(app, &name).await;

        for (feature, key) in FEATURES {
            let off_form = format!("ai_switch_feature_off_{key}");
            let on_form = format!("ai_switch_feature_on_{key}");
            let off_path = format!("/admin/system/ai/feature/{key}/off");
            let on_path = format!("/admin/system/ai/feature/{key}/on");

            // No reason, no change.
            let (_, html) = get(app, &cookies, PAGE).await;
            let (status, _, refused) = submit(
                app,
                &cookies,
                &html,
                &off_form,
                &off_path,
                &[("reason", "")],
            )
            .await;
            assert_ne!(status, StatusCode::SEE_OTHER, "{key}");
            assert!(refused.contains("Say why AI is being turned off."), "{key}");
            assert!(
                app.state.ai_providers().ai_status().await.features[&feature].allowed,
                "{key} stays on without a reason"
            );

            let (_, html) = get(app, &cookies, PAGE).await;
            let reason = format!("Pause {key} {name}");
            let (status, location, _) = submit(
                app,
                &cookies,
                &html,
                &off_form,
                &off_path,
                &[("reason", &reason)],
            )
            .await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{key}");
            assert_eq!(location.as_deref(), Some(PAGE));
            let status = app.state.ai_providers().ai_status().await;
            assert_eq!(status.state, "partial", "{key}");
            for (other, other_key) in FEATURES {
                assert_eq!(
                    status.features[&other].allowed,
                    other != feature,
                    "only {key} is off, not {other_key}"
                );
            }
            assert_eq!(
                status.features[&feature].refusal.as_ref().unwrap().level,
                AiLevel::Feature
            );
            let entry = last_audit(app, &name).await;
            assert_cli_shape(&entry);
            assert_eq!(entry["level"], "feature");
            assert_eq!(entry["feature"], key);
            assert_eq!(entry["off"], true);
            assert_eq!(entry["features_off"], key);

            let (_, html) = get(app, &cookies, PAGE).await;
            assert!(common::form_in(&html, &off_form).is_none(), "{key}");
            let (status, _, _) = submit(app, &cookies, &html, &on_form, &on_path, &[]).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{key}");
            assert_eq!(app.state.ai_providers().ai_status().await.state, "on");
            let entry = last_audit(app, &name).await;
            assert_cli_shape(&entry);
            assert_eq!(entry["feature"], key);
            assert_eq!(entry["off"], false);
        }
    });
}

/// Without the permission the page and every change are refused.
#[test]
fn a_user_without_the_permission_gets_403() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies) =
            common::user_holding(app, "aisw_noperm", &["access administration pages"]).await;
        own_the_switch(app, &common::username("aisw_noperm")).await;
        // A token the session really holds, so only the permission can refuse.
        let (_, front) = get(app, &cookies, "/").await;
        let marker = "name=\"csrf-token\" content=\"";
        let token = front
            .find(marker)
            .map(|at| {
                let start = at + marker.len();
                front[start..start + front[start..].find('"').unwrap()].to_string()
            })
            .unwrap_or_default();

        let (status, _) = get(app, &cookies, PAGE).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for path in [
            "/admin/system/ai/off",
            "/admin/system/ai/off/confirm",
            "/admin/system/ai/on",
            "/admin/system/ai/feature/search/off",
            "/admin/system/ai/feature/search/on",
        ] {
            let body = format!("_token={}&reason=because", enc(&token));
            let (status, _, _) = post(app, &cookies, path, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        }
        assert_eq!(app.state.ai_providers().ai_status().await.state, "on");
    });
}

/// `body` without its `_token` pair.
fn without_token(body: &str) -> String {
    body.split('&')
        .filter(|pair| !pair.starts_with("_token="))
        .collect::<Vec<_>>()
        .join("&")
}

/// Post the form `form_id` on `html` to `action` without its CSRF token, and
/// assert the token check refused it.
async fn post_without_token(
    app: &TestApp,
    cookies: &str,
    html: &str,
    form_id: &str,
    action: &str,
    fields: &str,
) {
    let body = format!(
        "{}{fields}",
        without_token(&common::form_fields(html, form_id))
    );
    assert!(body.contains("_form_build_id="), "{form_id}: {body}");
    let (status, _, refused) = post(app, cookies, action, body).await;
    assert_ne!(status, StatusCode::SEE_OTHER, "{action}");
    assert!(
        refused.contains("Invalid or expired form token"),
        "{action} is refused for its missing token: {status} {refused:.600}"
    );
}

/// Each change, posted from its own valid form with only the CSRF token
/// left out, is refused by the token check and changes nothing.
#[test]
fn a_missing_csrf_token_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let (name, cookies) = ai_admin(app, "aisw_csrf").await;
        own_the_switch(app, &name).await;
        let reason = format!("&reason={}", enc("No token here"));

        // All AI off, first step, and one feature off.
        let (_, html) = get(app, &cookies, PAGE).await;
        post_without_token(
            app,
            &cookies,
            &html,
            "ai_switch_off_form",
            "/admin/system/ai/off",
            &reason,
        )
        .await;
        post_without_token(
            app,
            &cookies,
            &html,
            "ai_switch_feature_off_search",
            "/admin/system/ai/feature/search/off",
            &reason,
        )
        .await;

        // The confirmation, staged by a valid first step.
        let (_, html) = get(app, &cookies, PAGE).await;
        let (status, _, confirm) = submit(
            app,
            &cookies,
            &html,
            "ai_switch_off_form",
            "/admin/system/ai/off",
            &[("reason", "Staged for the token check")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{confirm:.400}");
        post_without_token(
            app,
            &cookies,
            &confirm,
            "ai_switch_confirm_form",
            "/admin/system/ai/off/confirm",
            "",
        )
        .await;
        assert_eq!(app.state.ai_providers().ai_status().await.state, "on");
        assert!(stored(app).await.get("changed_by").is_none());

        // Turning back on, all AI and one feature, from a site with both off.
        let ai = app.state.ai_providers();
        let actor = format!("test {name}");
        ai.set_ai_off(true, Some(AiFeature::Search), &actor, "Staged")
            .await
            .unwrap();
        ai.set_ai_off(true, None, &actor, "Staged").await.unwrap();
        let (_, html) = get(app, &cookies, PAGE).await;
        post_without_token(
            app,
            &cookies,
            &html,
            "ai_switch_on_form",
            "/admin/system/ai/on",
            "",
        )
        .await;
        post_without_token(
            app,
            &cookies,
            &html,
            "ai_switch_feature_on_search",
            "/admin/system/ai/feature/search/on",
            "",
        )
        .await;
        let status = ai.ai_status().await;
        assert_eq!(status.state, "off");
        let row = stored(app).await;
        assert_eq!(row["emergency_off"], true);
        assert_eq!(row["features_off"], serde_json::json!(["search"]));
    });
}

/// Two confirmations open at once in one session each turn AI off with the
/// reason they showed, not with the one given last.
#[test]
fn each_confirmation_keeps_the_reason_it_showed() {
    run_test(async {
        let app = shared_app().await;
        let (name, cookies) = ai_admin(app, "aisw_twotabs").await;
        own_the_switch(app, &name).await;

        let mut confirmations = Vec::new();
        for tab in ["first", "second"] {
            let (_, html) = get(app, &cookies, PAGE).await;
            let reason = format!("Reason from the {tab} tab {name}");
            let (status, _, confirm) = submit(
                app,
                &cookies,
                &html,
                "ai_switch_off_form",
                "/admin/system/ai/off",
                &[("reason", &reason)],
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{confirm:.400}");
            assert!(confirm.contains(&reason));
            confirmations.push((reason, confirm));
        }

        let (reason, confirm) = &confirmations[0];
        let (status, _, _) = submit(
            app,
            &cookies,
            confirm,
            "ai_switch_confirm_form",
            "/admin/system/ai/off/confirm",
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let refusal = app.state.ai_providers().ai_status().await.features[&AiFeature::Search]
            .refusal
            .clone()
            .expect("all AI is off");
        assert_eq!(
            &refusal.reason, reason,
            "the first tab's confirmation records its own reason"
        );
        assert_eq!(last_audit(app, &name).await["reason"], reason.as_str());
    });
}

/// A switch setting that cannot be read refuses every feature, and the page
/// says so and offers no switch rather than showing features as on.
#[test]
fn an_unreadable_setting_shows_no_switch() {
    run_test(async {
        let app = shared_app().await;
        let (name, cookies) = ai_admin(app, "aisw_unread").await;
        own_the_switch(app, &name).await;
        SiteConfig::set(&app.db, "ai_switch", serde_json::json!("not a switch"))
            .await
            .unwrap();

        let (status, html) = get(app, &cookies, PAGE).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("The AI switch setting could not be read"),
            "{html:.3000}"
        );
        assert!(
            !html.contains("<form id=\"ai_switch_"),
            "no switch is offered for a setting that cannot be read"
        );
        assert!(
            !html.contains("badge--success"),
            "no feature is shown as on"
        );
    });
}

/// The page lists the ten newest changes, newest first.
#[test]
fn the_page_lists_the_ten_newest_changes() {
    run_test(async {
        let app = shared_app().await;
        let (name, cookies) = ai_admin(app, "aisw_recent").await;
        own_the_switch(app, &name).await;
        let ai = app.state.ai_providers();
        let actor = format!("test {name}");
        let reasons: Vec<String> = (1..=12).map(|n| format!("Change {n:02} {name}")).collect();
        for (n, reason) in reasons.iter().enumerate() {
            ai.set_ai_off(n % 2 == 0, Some(AiFeature::Search), &actor, reason)
                .await
                .unwrap();
        }

        let (_, html) = get(app, &cookies, PAGE).await;
        let at = html
            .find("ai-switch-recent-heading")
            .expect("the recent changes");
        let table = &html[at..at + html[at..].find("</table>").expect("a table")];
        assert_eq!(table.matches("<tr><td>").count(), 10, "{table}");
        assert!(
            !table.contains(&reasons[0]),
            "the oldest change is not listed"
        );
        assert!(
            !table.contains(&reasons[1]),
            "the second oldest is not listed"
        );
        let positions: Vec<usize> = reasons[2..]
            .iter()
            .map(|r| {
                table
                    .find(r.as_str())
                    .unwrap_or_else(|| panic!("{r} is listed"))
            })
            .collect();
        assert!(
            positions.windows(2).all(|w| w[0] > w[1]),
            "newest first: {positions:?}"
        );
    });
}

// =============================================================================
// The banner
// =============================================================================

/// Every admin page names what is off, at which level, who turned it off,
/// when, and why, and says nothing once everything is back on.
#[test]
fn every_admin_page_carries_the_banner_while_anything_is_off() {
    run_test(async {
        let app = shared_app().await;
        // An administrator sees every page; someone who may only enter the
        // admin sees the banner too, though they may not change the switch.
        let name = common::username("aisw_banner");
        let cookies = app
            .create_and_login_admin(&name, "Password123!", &format!("{name}@test.local"))
            .await;
        let (_, viewer) =
            common::user_holding(app, "aisw_banner_view", &["access administration pages"]).await;
        own_the_switch(app, &name).await;
        let ai = app.state.ai_providers();
        let pages = [
            "/admin",
            "/admin/content",
            "/admin/system/ai-chat",
            "/admin/system/ai-providers",
            PAGE,
        ];

        let banner = |html: &str| -> Option<String> {
            let at = html.find("class=\"ai-switch-banner")?;
            let start = html[..at].rfind('<')?;
            let end = at + html[at..].find("</div>")?;
            Some(html[start..end].to_string())
        };

        for path in pages {
            let (status, html) = get(app, &cookies, path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(
                banner(&html).is_none(),
                "{path} has no banner while all is on"
            );
        }

        let actor = format!("test {name}");
        let reason = format!("Emergency drill {name}");
        ai.set_ai_off(true, None, &actor, &reason).await.unwrap();
        let changed_at = stored(app).await["changed_at"].as_i64().unwrap();
        let when = chrono::DateTime::from_timestamp(changed_at, 0)
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
        for path in pages {
            let (status, html) = get(app, &cookies, path).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "{path} stays reachable while AI is off"
            );
            let banner = banner(&html).unwrap_or_else(|| panic!("{path} has the banner"));
            assert!(banner.contains("role=\"status\""), "{path}: {banner}");
            assert!(banner.contains("All AI is off"), "{path}: {banner}");
            assert!(banner.contains(&actor), "who: {banner}");
            assert!(banner.contains(&reason), "why: {banner}");
            assert!(
                banner.contains(&format!("datetime=\"{when}\"")),
                "when: {banner}"
            );
            assert!(
                !banner.contains("<button"),
                "the banner cannot be dismissed: {banner}"
            );
        }
        let (_, html) = get(app, &viewer, "/admin").await;
        let shown = banner(&html).expect("anyone with admin access sees the banner");
        assert!(shown.contains(&reason), "{shown}");

        // One feature off names the feature.
        ai.set_ai_off(false, None, &actor, "back on").await.unwrap();
        let reason = format!("Generation review {name}");
        ai.set_ai_off(true, Some(AiFeature::Generation), &actor, &reason)
            .await
            .unwrap();
        let (_, html) = get(app, &cookies, "/admin/content").await;
        let shown = banner(&html).expect("a banner while one feature is off");
        assert!(shown.contains("Writing and generation"), "{shown}");
        assert!(!shown.contains("All AI is off"), "{shown}");
        assert!(shown.contains(&reason), "{shown}");
        assert!(shown.contains(&actor), "{shown}");

        // A later change to another feature, by someone else, leaves the
        // record of the first as it was.
        let other = format!("other {name}");
        let other_reason = format!("Search reindex {name}");
        ai.set_ai_off(true, Some(AiFeature::Search), &other, &other_reason)
            .await
            .unwrap();
        let (_, html) = get(app, &cookies, "/admin/content").await;
        let shown = banner(&html).expect("a banner while two features are off");
        let generation = shown
            .split("<p")
            .find(|line| line.contains("Writing and generation"))
            .expect("a line for generation");
        assert!(generation.contains(&reason), "{shown}");
        assert!(generation.contains(&actor), "{shown}");
        assert!(!generation.contains(&other_reason), "{shown}");
        let search = shown
            .split("<p")
            .find(|line| line.contains(&other_reason))
            .expect("a line for search");
        assert!(search.contains(&other), "{shown}");
        let refusal = ai.ai_status().await.features[&AiFeature::Generation]
            .refusal
            .clone()
            .unwrap();
        assert_eq!(refusal.reason, reason);
        ai.set_ai_off(false, Some(AiFeature::Search), &other, "back on")
            .await
            .unwrap();

        ai.set_ai_off(false, Some(AiFeature::Generation), &actor, "back on")
            .await
            .unwrap();
        for path in pages {
            let (_, html) = get(app, &cookies, path).await;
            assert!(
                banner(&html).is_none(),
                "{path} drops the banner once all is on"
            );
        }
    });
}

// =============================================================================
// Hidden, not broken
// =============================================================================

/// The chat widget is gone from a page while visitor chat is off.
#[test]
fn the_chat_widget_is_absent_while_visitor_chat_is_off() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("aisw_chat");
        own_the_switch(app, &name).await;
        // An item page of its own, the only page this tile appears on.
        let item = uuid::Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, created, changed) \
             VALUES ($1, 'page', 'AI switch chat page', '{}'::jsonb, 1, $2, $3::uuid, $4, $4)",
        )
        .bind(item)
        .bind(uuid::Uuid::nil())
        .bind(uuid::Uuid::parse_str(trovato_sdk::types::LIVE_STAGE_UUID).unwrap())
        .bind(chrono::Utc::now().timestamp())
        .execute(&app.db)
        .await
        .expect("seed a page");
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(item)
                .execute(&db)
                .await
                .unwrap();
        });
        let path = format!("/item/{item}");
        let tile = app
            .state
            .tiles()
            .create(CreateTile {
                machine_name: format!("aisw_chat_{}", &item.simple().to_string()[20..]),
                label: "Ask us".into(),
                region: Some("sidebar".into()),
                tile_type: Some("chat".into()),
                config: Some(serde_json::json!({})),
                visibility: Some(serde_json::json!({"paths": [path.clone()]})),
                weight: Some(0),
                status: Some(1),
                plugin: None,
                stage_id: None,
            })
            .await
            .expect("create the chat tile");
        let tiles = app.state.tiles().clone();
        common::defer_cleanup(move || async move {
            let _ = tiles.delete(tile.id).await;
        });

        let (status, html) = get(app, "", &path).await;
        assert_eq!(status, StatusCode::OK, "{html:.400}");
        assert!(
            html.contains("class=\"chat-widget\""),
            "on: the widget renders"
        );

        let actor = format!("test {name}");
        app.state
            .ai_providers()
            .set_ai_off(true, Some(AiFeature::VisitorChat), &actor, "chat paused")
            .await
            .unwrap();
        let (status, html) = get(app, "", &path).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            !html.contains("chat-widget"),
            "off: neither the widget nor its script"
        );
    });
}

/// The search page asks for no AI expansion or summary while search AI is off.
#[test]
fn the_search_page_drops_its_ai_steps_while_search_is_off() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("aisw_search");
        own_the_switch(app, &name).await;
        // The AI steps are the browser search's, served once an index is
        // published (B284): publish its pointer, as a built index does.
        let dir = app.state.runtime().pagefind_output_dir.clone();
        let pointer = dir.join("pagefind-entry.json");
        if !pointer.exists() {
            std::fs::create_dir_all(&dir).expect("create the output directory");
            std::fs::write(&pointer, "{}").expect("write the pointer");
            common::defer_cleanup(move || async move {
                let _ = std::fs::remove_file(pointer);
            });
        }

        let (_, html) = get(app, "", "/search?q=aisw").await;
        assert!(html.contains("\"AI_EXPAND_QUERY\":true"), "on: {html:.200}");
        assert!(html.contains("\"AI_SUMMARIZE\":true"));

        let actor = format!("test {name}");
        app.state
            .ai_providers()
            .set_ai_off(true, Some(AiFeature::Search), &actor, "search paused")
            .await
            .unwrap();
        let (_, html) = get(app, "", "/search?q=aisw").await;
        assert!(html.contains("\"AI_EXPAND_QUERY\":false"));
        assert!(html.contains("\"AI_SUMMARIZE\":false"));
    });
}

/// The assist buttons `trovato_ai` adds to an item form are gone, with their
/// script, while generation is off.
#[test]
fn the_assist_buttons_are_absent_while_generation_is_off() {
    use std::sync::Arc as StdArc;
    use tower_sessions::{MemoryStore, Session};
    use trovato_kernel::form::{Form, FormElement, FormService, FormState};
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{
        RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext,
    };

    run_test(async {
        let app = shared_app().await;
        let name = common::username("aisw_assist");
        own_the_switch(app, &name).await;

        let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
        runtime
            .load_plugin(&common::project_root().join("plugins").join("trovato_ai"))
            .expect("load trovato_ai (run ./scripts/ci-build-plugins.sh first)");
        let runtime = StdArc::new(runtime);
        let registry = StdArc::new(TapRegistry::from_plugins(&runtime));
        let dispatcher = StdArc::new(TapDispatcher::new(StdArc::clone(&runtime), registry));
        let forms = FormService::new(app.db.clone(), dispatcher, Arc::clone(app.state.theme()));
        let services = RequestServices::for_background(
            app.db.clone(),
            Some(app.state.ai_providers().clone()),
            Some(app.state.ai_budgets().clone()),
            reqwest::Client::new(),
        )
        .with_plugin_runtime(StdArc::clone(&runtime));
        let editor = UserContext::administrator(uuid::Uuid::now_v7(), vec!["use ai chat".into()]);
        let state = RequestState::new(editor, services);

        let render = || async {
            let session = Session::new(None, StdArc::new(MemoryStore::default()), None);
            let form = Form::new("item_aisw_form")
                .action("/item/add/page")
                .element("title", FormElement::textfield().title("Title"));
            let built = forms
                .build(form, &session, &state, FormState::new("item_aisw_form", ""))
                .await
                .expect("build the form");
            app.state.theme().render_form(&built).expect("render")
        };

        let html = render().await;
        assert!(html.contains("ai-assist-btn"), "on: the button renders");
        assert!(html.contains("ai-assist.js"), "on: with its script");

        let actor = format!("test {name}");
        app.state
            .ai_providers()
            .set_ai_off(true, Some(AiFeature::Generation), &actor, "assist paused")
            .await
            .unwrap();
        let html = render().await;
        assert!(!html.contains("ai-assist-btn"), "off: no button");
        assert!(!html.contains("ai-assist.js"), "off: no script");

        // Everything off hides them too.
        app.state
            .ai_providers()
            .set_ai_off(false, Some(AiFeature::Generation), &actor, "on")
            .await
            .unwrap();
        app.state
            .ai_providers()
            .set_ai_off(true, None, &actor, "all paused")
            .await
            .unwrap();
        let html = render().await;
        assert!(!html.contains("ai-assist-btn"), "emergency off: no button");
    });
}
