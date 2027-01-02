//! The write policy and proposals (B419b): which callers run a write and which
//! get a stored proposal, what applying one checks, and what is on the record.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use serde_json::{Value, json};
use sqlx::Row;
use trovato_kernel::models::api_token::ApiToken;
use trovato_kernel::tools::{Channel, Mode, Principal, ToolError, invoke, proposals};
use uuid::Uuid;

/// `proposals::expire` expires every overdue proposal in the database, so a
/// test that sweeps holds this alone, in every process on the database, and
/// a test that backdates a proposal it expects no one else to expire holds it
/// shared until its cleanup: otherwise a sweep in this or the other flake gate
/// lane expires that proposal under it.
static SWEEP: common::SiteLock = common::SiteLock::new("tool_proposals_test:expire_sweep");

struct Actors {
    admin: Uuid,
    admin_cookies: String,
}

async fn body_text(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8_000_000).await.unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

/// An administrator, with everything they leave behind removed at the end.
async fn actors(app: &TestApp) -> Actors {
    let name = common::username("prop_admin");
    app.create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let admin = common::user_id_of(app, &name).await;
    let admin_cookies = app.login(&name, "test-password-123").await;
    cleanup_for(app, admin);
    Actors {
        admin,
        admin_cookies,
    }
}

/// Remove the proposals, audit rows and items a user's calls left.
fn cleanup_for(app: &TestApp, user: Uuid) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query(
            "DELETE FROM item WHERE author_id = $1 OR id IN \
             (SELECT (input->>'id')::uuid FROM tool_proposal WHERE user_id = $1 AND input ? 'id')",
        )
        .bind(user)
        .execute(&pool)
        .await;
        let _ = sqlx::query("DELETE FROM tool_proposal WHERE user_id = $1 OR decided_by = $1")
            .bind(user)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM tool_invocation WHERE user_id = $1")
            .bind(user)
            .execute(&pool)
            .await;
    });
}

async fn mint(app: &TestApp, user: Uuid) -> (Uuid, String) {
    let (token, raw) = ApiToken::create(
        &app.db,
        user,
        "proposals test",
        &trovato_kernel::auth_scope::TokenGrant::full(),
    )
    .await
    .unwrap();
    let pool = app.db.clone();
    let id = token.id;
    common::defer_cleanup(move || async move {
        let _ = ApiToken::delete(&pool, id, user).await;
    });
    (token.id, raw)
}

/// A principal for a real token of `user`: the invoker reads the token's grant
/// from the database on every call, so a principal must name one.
async fn token_principal(app: &TestApp, user: Uuid) -> Principal {
    let (id, _) = mint(app, user).await;
    Principal::api_token(user, id)
}

async fn api(app: &TestApp, raw: &str, name: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/tools/{name}"))
        .header(header::AUTHORIZATION, format!("Bearer {raw}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            "x-forwarded-for",
            format!("10.78.{}.{}", Uuid::new_v4().as_u128() % 250, 7),
        )
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.request(request).await;
    let status = response.status();
    let text = body_text(response).await;
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn item_count(app: &TestApp, title: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE title = $1")
        .bind(title)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn item_exists(app: &TestApp, id: Uuid) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
        > 0
}

/// Create an item as the person, directly (a session runs writes).
async fn make_item(app: &TestApp, user: Uuid, title: &str) -> Uuid {
    let out = invoke(
        &app.state,
        &Principal::session(user),
        Channel::Form,
        "item_create",
        json!({"content_type": "page", "title": title, "fields": {}}),
        Mode::Execute,
    )
    .await
    .unwrap_or_else(|e| panic!("create {title}: {e:?}"))
    .into_value();
    out["id"].as_str().unwrap().parse().unwrap()
}

fn is_proposal(value: &Value) -> bool {
    value.get("proposal_id").is_some()
        && value.get("summary").is_some()
        && value.get("effect").is_some()
        && value.get("review_url").is_some()
}

async fn proposal_state(app: &TestApp, id: &str) -> String {
    sqlx::query_scalar("SELECT state FROM tool_proposal WHERE id = $1::uuid")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Press a button on a proposal's page as a person at a browser.
async fn press(app: &TestApp, cookies: &str, id: &str, button: &str, extra: &str) -> StatusCode {
    let page = app
        .request_with_cookies(
            Request::get(format!("/admin/proposals/{id}"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = page.status();
    if status != StatusCode::OK {
        return status;
    }
    let html = body_text(page).await;
    let form_id = format!("proposal_{button}_form");
    // A decided proposal offers no buttons: there is nothing to press.
    if common::form_in(&html, &form_id).is_none() {
        return StatusCode::CONFLICT;
    }
    let mut body = common::form_fields(&html, &form_id);
    body.push_str(extra);
    app.request_with_cookies(
        Request::post(format!("/admin/proposals/{id}/{button}"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
    .status()
}

async fn invocations(app: &TestApp, proposal: &str) -> Vec<(String, String)> {
    sqlx::query(
        "SELECT outcome, tool FROM tool_invocation WHERE proposal_id = $1::uuid ORDER BY created, id",
    )
    .bind(proposal)
    .fetch_all(&app.db)
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("outcome"), r.get("tool")))
    .collect()
}

#[test]
fn the_caller_by_effect_matrix() {
    run_test(async {
        let app = shared_app().await;
        let a = actors(app).await;
        let (_, raw) = mint(app, a.admin).await;
        let mut matrix: Vec<String> = Vec::new();

        let callers: [(&str, Principal, Channel); 4] = [
            ("session", Principal::session(a.admin), Channel::Api),
            (
                "api_token",
                token_principal(app, a.admin).await,
                Channel::Api,
            ),
            ("mcp", token_principal(app, a.admin).await, Channel::Mcp),
            ("assistant", Principal::session(a.admin), Channel::Assistant),
        ];
        for (name, principal, channel) in callers {
            // read: runs for everyone.
            let read = invoke(
                &app.state,
                &principal,
                channel,
                "item_list",
                json!({}),
                Mode::Execute,
            )
            .await
            .unwrap()
            .into_value();
            assert!(!is_proposal(&read), "{name} read must run");
            matrix.push(format!("{name:10} read        ran"));

            // write.
            let title = format!("matrix-{name}-{}", Uuid::now_v7().simple());
            let out = invoke(
                &app.state,
                &principal,
                channel,
                "item_create",
                json!({"content_type": "page", "title": title, "fields": {}}),
                Mode::Execute,
            )
            .await
            .unwrap()
            .into_value();
            let direct = name == "session";
            assert_eq!(is_proposal(&out), !direct, "{name} write: {out}");
            assert_eq!(
                item_count(app, &title).await,
                i64::from(direct),
                "{name} write changed the database wrongly"
            );
            matrix.push(format!(
                "{name:10} write       {}",
                if direct { "ran" } else { "proposal" }
            ));

            // destructive.
            let victim = make_item(
                app,
                a.admin,
                &format!("victim-{name}-{}", Uuid::now_v7().simple()),
            )
            .await;
            let out = invoke(
                &app.state,
                &principal,
                channel,
                "item_delete",
                json!({"id": victim}),
                Mode::Execute,
            )
            .await
            .unwrap()
            .into_value();
            assert_eq!(is_proposal(&out), !direct, "{name} destructive: {out}");
            assert_eq!(
                item_exists(app, victim).await,
                !direct,
                "{name} destructive changed the database wrongly"
            );
            if !direct {
                assert_eq!(out["effect"], "destructive");
            }
            matrix.push(format!(
                "{name:10} destructive {}",
                if direct { "ran" } else { "proposal" }
            ));
        }

        // On the JSON API a token write is HTTP 202 with the receipt.
        let title = format!("matrix-http-{}", Uuid::now_v7().simple());
        let (status, body) = api(
            app,
            &raw,
            "item_create",
            json!({"content_type": "page", "title": title, "fields": {}}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert!(is_proposal(&body), "{body}");
        assert_eq!(item_count(app, &title).await, 0);
        let (status, _) = api(app, &raw, "item_list", json!({})).await;
        assert_eq!(status, StatusCode::OK);

        println!("caller     effect      outcome\n{}", matrix.join("\n"));
        let _ = &a.admin_cookies;
    });
}

#[test]
fn applying_runs_the_stored_input_as_the_person_and_is_audited() {
    run_test(async {
        let app = shared_app().await;
        let a = actors(app).await;
        let title = format!("applied-{}", Uuid::now_v7().simple());
        let out = invoke(
            &app.state,
            &token_principal(app, a.admin).await,
            Channel::Mcp,
            "item_create",
            json!({"content_type": "page", "title": title, "fields": {}}),
            Mode::Execute,
        )
        .await
        .unwrap()
        .into_value();
        let id = out["proposal_id"].as_str().unwrap().to_string();
        assert_eq!(proposal_state(app, &id).await, "proposed");
        assert_eq!(
            item_count(app, &title).await,
            0,
            "nothing changes before apply"
        );

        // The list and the page show it.
        let list = app
            .request_with_cookies(
                Request::get("/admin/proposals")
                    .body(Body::empty())
                    .unwrap(),
                &a.admin_cookies,
            )
            .await;
        assert_eq!(list.status(), StatusCode::OK);
        assert!(body_text(list).await.contains(&title));

        let status = press(app, &a.admin_cookies, &id, "apply", "").await;
        assert!(status.is_redirection() || status.is_success(), "{status}");
        assert_eq!(item_count(app, &title).await, 1);
        assert_eq!(proposal_state(app, &id).await, "applied");
        let decided_by: Uuid =
            sqlx::query_scalar("SELECT decided_by FROM tool_proposal WHERE id = $1::uuid")
                .bind(&id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(decided_by, a.admin);

        // One row for the proposal, one for the apply.
        let rows = invocations(app, &id).await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].0, "proposal");
        assert_eq!(rows[1].0, "ok");

        // A second apply does nothing: the page offers no button, and the
        // apply path itself refuses a closed proposal.
        assert_eq!(
            press(app, &a.admin_cookies, &id, "apply", "").await,
            StatusCode::CONFLICT
        );
        let again = proposals::apply(&app.state, a.admin, id.parse().unwrap(), true).await;
        assert!(
            matches!(again, Err(proposals::DecideError::Closed(_))),
            "{again:?}"
        );
        assert_eq!(item_count(app, &title).await, 1);
    });
}

#[test]
fn a_person_without_the_permission_cannot_apply() {
    run_test(async {
        let app = shared_app().await;
        let a = actors(app).await;
        // May review proposals, but may not create content.
        let (reviewer, cookies) =
            common::user_holding(app, "prop_reviewer", &["apply proposals", "access content"])
                .await;
        cleanup_for(app, reviewer);
        let title = format!("denied-{}", Uuid::now_v7().simple());
        let out = invoke(
            &app.state,
            &token_principal(app, a.admin).await,
            Channel::Mcp,
            "item_create",
            json!({"content_type": "page", "title": title, "fields": {}}),
            Mode::Execute,
        )
        .await
        .unwrap()
        .into_value();
        let id = out["proposal_id"].as_str().unwrap().to_string();
        press(app, &cookies, &id, "apply", "").await;
        assert_eq!(
            item_count(app, &title).await,
            0,
            "applied without the permission"
        );
        assert_eq!(proposal_state(app, &id).await, "proposed");
        let refused = invocations(app, &id).await;
        assert!(refused.iter().any(|(o, _)| o == "forbidden"), "{refused:?}");

        // A user with no right to review at all cannot even open it.
        let (nobody, nobody_cookies) =
            common::user_holding(app, "prop_nobody", &["access content"]).await;
        cleanup_for(app, nobody);
        let status = press(app, &nobody_cookies, &id, "apply", "").await;
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
            "{status}"
        );
        assert_eq!(item_count(app, &title).await, 0);
    });
}

#[test]
fn applying_after_the_item_became_inaccessible_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let a = actors(app).await;
        let item = make_item(app, a.admin, &format!("gone-{}", Uuid::now_v7().simple())).await;
        let out = invoke(
            &app.state,
            &token_principal(app, a.admin).await,
            Channel::Mcp,
            "item_update",
            json!({"id": item, "title": "renamed", "fields": {}}),
            Mode::Execute,
        )
        .await
        .unwrap()
        .into_value();
        let id = out["proposal_id"].as_str().unwrap().to_string();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item)
            .execute(&app.db)
            .await
            .unwrap();

        press(app, &a.admin_cookies, &id, "apply", "").await;
        assert!(!item_exists(app, item).await);
        assert_eq!(
            proposal_state(app, &id).await,
            "proposed",
            "a refused apply is not an apply"
        );
        let rows = invocations(app, &id).await;
        assert!(rows.iter().any(|(o, _)| o == "not_found"), "{rows:?}");
    });
}

#[test]
fn rejecting_and_expiring_change_nothing_and_leave_records() {
    run_test(async {
        let app = shared_app().await;
        let a = actors(app).await;
        let victim = make_item(app, a.admin, &format!("kept-{}", Uuid::now_v7().simple())).await;
        let propose = || async {
            invoke(
                &app.state,
                &token_principal(app, a.admin).await,
                Channel::Mcp,
                "item_delete",
                json!({"id": victim}),
                Mode::Execute,
            )
            .await
            .unwrap()
            .into_value()["proposal_id"]
                .as_str()
                .unwrap()
                .to_string()
        };

        let rejected = propose().await;
        let status = press(app, &a.admin_cookies, &rejected, "reject", "").await;
        assert!(status.is_redirection() || status.is_success(), "{status}");
        assert_eq!(proposal_state(app, &rejected).await, "rejected");
        assert!(item_exists(app, victim).await);
        let rows = invocations(app, &rejected).await;
        assert_eq!(
            rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["proposal", "rejected"]
        );

        SWEEP.hold().await;
        let expired = propose().await;
        sqlx::query("UPDATE tool_proposal SET expires = 1 WHERE id = $1::uuid")
            .bind(&expired)
            .execute(&app.db)
            .await
            .unwrap();
        let swept = trovato_kernel::tools::proposals::expire(&app.db)
            .await
            .unwrap();
        assert!(swept >= 1);
        assert_eq!(proposal_state(app, &expired).await, "expired");
        // An expired proposal cannot be applied.
        press(app, &a.admin_cookies, &expired, "apply", "&confirm=1").await;
        let late = proposals::apply(&app.state, a.admin, expired.parse().unwrap(), true).await;
        assert!(
            matches!(late, Err(proposals::DecideError::Closed(_))),
            "{late:?}"
        );
        assert!(item_exists(app, victim).await);
        assert_eq!(proposal_state(app, &expired).await, "expired");

        // A destructive apply needs the confirmation.
        let pending = propose().await;
        press(app, &a.admin_cookies, &pending, "apply", "").await;
        assert!(
            item_exists(app, victim).await,
            "applied without the confirm"
        );
        assert_eq!(proposal_state(app, &pending).await, "proposed");
        press(app, &a.admin_cookies, &pending, "apply", "&confirm=1").await;
        assert!(!item_exists(app, victim).await);
        assert_eq!(proposal_state(app, &pending).await, "applied");
    });
}

#[test]
fn proposal_get_shows_a_requester_only_their_own() {
    run_test(async {
        let app = shared_app().await;
        let a = actors(app).await;
        let (other, _) = common::user_holding(
            app,
            "prop_other",
            &["access content", "create page content"],
        )
        .await;
        cleanup_for(app, other);
        let out = invoke(
            &app.state,
            &token_principal(app, a.admin).await,
            Channel::Mcp,
            "item_create",
            json!({"content_type": "page", "title": format!("pg-{}", Uuid::now_v7().simple()), "fields": {}}),
            Mode::Execute,
        )
        .await
        .unwrap()
        .into_value();
        let id = out["proposal_id"].as_str().unwrap().to_string();

        let mine = invoke(
            &app.state,
            &token_principal(app, a.admin).await,
            Channel::Mcp,
            "proposal_get",
            json!({"proposal_id": id}),
            Mode::Execute,
        )
        .await
        .unwrap()
        .into_value();
        assert_eq!(mine["state"], "proposed");

        let theirs = invoke(
            &app.state,
            &token_principal(app, other).await,
            Channel::Mcp,
            "proposal_get",
            json!({"proposal_id": id}),
            Mode::Execute,
        )
        .await;
        assert!(
            matches!(theirs, Err(ToolError::NotFound { .. })),
            "{theirs:?}"
        );
    });
}

/// A proposal `requester` makes over MCP, by tool and input.
async fn mcp_proposal(app: &TestApp, requester: Uuid, tool: &str, input: Value) -> String {
    invoke(
        &app.state,
        &token_principal(app, requester).await,
        Channel::Mcp,
        tool,
        input,
        Mode::Execute,
    )
    .await
    .unwrap()
    .into_value()["proposal_id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn a_requester_reads_only_ids_of_what_another_person_applied() {
    run_test(async {
        let app = shared_app().await;
        let a = actors(app).await;
        let (requester, _) = common::user_holding(
            app,
            "prop_asker",
            &["access content", "create page content"],
        )
        .await;
        cleanup_for(app, requester);
        let title = format!("outcome-{}", Uuid::now_v7().simple());
        let id = mcp_proposal(
            app,
            requester,
            "item_create",
            json!({"content_type": "page", "title": title, "fields": {}}),
        )
        .await;
        proposals::apply(&app.state, a.admin, id.parse().unwrap(), false)
            .await
            .unwrap();

        let seen = invoke(
            &app.state,
            &token_principal(app, requester).await,
            Channel::Mcp,
            "proposal_get",
            json!({"proposal_id": id}),
            Mode::Execute,
        )
        .await
        .unwrap()
        .into_value();
        assert_eq!(seen["state"], "applied");
        let outcome: Value = serde_json::from_str(seen["outcome"].as_str().unwrap()).unwrap();
        let keys: Vec<&String> = outcome.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["id"],
            "only the id, never the item as the applier read it: {seen}"
        );
    });
}

#[test]
fn a_stale_claim_is_never_run_again_or_closed_by_hand() {
    run_test(async {
        let app = shared_app().await;
        let a = actors(app).await;
        let title = format!("claimed-{}", Uuid::now_v7().simple());
        let id = mcp_proposal(
            app,
            a.admin,
            "item_create",
            json!({"content_type": "page", "title": title, "fields": {}}),
        )
        .await;
        // An apply whose process died long ago, outcome unknown.
        sqlx::query("UPDATE tool_proposal SET claimed_at = 1 WHERE id = $1::uuid")
            .bind(&id)
            .execute(&app.db)
            .await
            .unwrap();
        let again = proposals::apply(&app.state, a.admin, id.parse().unwrap(), false).await;
        assert!(
            matches!(again, Err(proposals::DecideError::Busy)),
            "{again:?}"
        );
        assert_eq!(
            item_count(app, &title).await,
            0,
            "a claimed proposal ran twice"
        );
        let rejected =
            proposals::reject(&app.state, a.admin, id.parse().unwrap(), Channel::Form).await;
        assert!(
            matches!(rejected, Err(proposals::DecideError::Busy)),
            "{rejected:?}"
        );
        assert_eq!(proposal_state(app, &id).await, "proposed");
    });
}

#[test]
fn deciding_an_expired_proposal_expires_only_that_one() {
    run_test(async {
        let app = shared_app().await;
        SWEEP.hold_shared().await;
        let a = actors(app).await;
        let input = || json!({"content_type": "page", "title": format!("late-{}", Uuid::now_v7().simple()), "fields": {}});
        let mine = mcp_proposal(app, a.admin, "item_create", input()).await;
        let other = mcp_proposal(app, a.admin, "item_create", input()).await;
        // Once `other` is overdue, any cron run on the database (another test
        // binary's, at the same time) may sweep it with `proposals::expire`,
        // which is not what this test is about. The sweep takes its rows
        // `FOR UPDATE SKIP LOCKED`, so a `FOR KEY SHARE` lock held until the
        // end keeps it off `other`. An update that writes no key column, as
        // expiring does, still goes through that lock, so an expiry of the one
        // proposal that reached `other` too would still change it and fail below.
        let mut shield = app.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM tool_proposal WHERE id = $1::uuid FOR KEY SHARE")
            .bind(&other)
            .fetch_one(&mut *shield)
            .await
            .unwrap();
        sqlx::query("UPDATE tool_proposal SET expires = 1 WHERE id IN ($1::uuid, $2::uuid)")
            .bind(&mine)
            .bind(&other)
            .execute(&app.db)
            .await
            .unwrap();
        let late = proposals::apply(&app.state, a.admin, mine.parse().unwrap(), false).await;
        assert!(
            matches!(late, Err(proposals::DecideError::Closed(_))),
            "{late:?}"
        );
        assert_eq!(proposal_state(app, &mine).await, "expired");
        assert_eq!(
            proposal_state(app, &other).await,
            "proposed",
            "a request expires the proposal it was about, not the site's"
        );
        shield.rollback().await.unwrap();
    });
}

#[test]
fn applying_as_a_person_without_access_to_the_item_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let a = actors(app).await;
        let item = make_item(
            app,
            a.admin,
            &format!("kept-title-{}", Uuid::now_v7().simple()),
        )
        .await;
        let before: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let id = mcp_proposal(
            app,
            a.admin,
            "item_update",
            json!({"id": item, "title": "renamed by a reviewer", "fields": {}}),
        )
        .await;
        // May review and holds the tool's permission, but may not edit this item.
        let (reviewer, _) =
            common::user_holding(app, "prop_noedit", &["apply proposals", "access content"]).await;
        cleanup_for(app, reviewer);
        let refused = proposals::apply(&app.state, reviewer, id.parse().unwrap(), false).await;
        assert!(
            matches!(refused, Err(proposals::DecideError::Refused(_))),
            "{refused:?}"
        );
        let after: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(after, before, "the item changed without edit access");
        assert_eq!(proposal_state(app, &id).await, "proposed");
        let rows = invocations(app, &id).await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].0, "proposal");
        assert_ne!(rows[1].0, "ok", "{rows:?}");
    });
}

#[test]
fn the_tool_filter_offers_and_finds_a_plugin_tool() {
    run_test(async {
        let app = shared_app().await;
        let a = actors(app).await;
        let tool = format!("zz_plugin_{}", &Uuid::now_v7().simple().to_string()[20..]);
        sqlx::query(
            "INSERT INTO tool_proposal (id, tool, input, user_id, credential_kind, channel, \
             summary, effect, created, expires) VALUES ($1, $2, '{}', $3, 'session', 'assistant', \
             'Paint the plugin widget', 'write', 1, 4102444800)",
        )
        .bind(Uuid::now_v7())
        .bind(&tool)
        .bind(a.admin)
        .execute(&app.db)
        .await
        .unwrap();
        let page = app
            .request_with_cookies(
                Request::get(format!("/admin/proposals?tool={tool}"))
                    .body(Body::empty())
                    .unwrap(),
                &a.admin_cookies,
            )
            .await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = body_text(page).await;
        assert!(
            html.contains(&format!(r#"value="{tool}""#)),
            "the filter offers the tool"
        );
        assert!(
            html.contains("Paint the plugin widget"),
            "the filter finds its proposal"
        );
    });
}

fn page_of(path: &str) -> Request<Body> {
    Request::builder().uri(path).body(Body::empty()).unwrap()
}

/// What a person asked to write in their own profile is shown to them and to who
/// administers accounts, not to everyone who may apply proposals: not in the
/// list, its count or its filter, nor by address.
#[test]
fn a_proposal_about_a_profile_is_for_the_person_and_account_administrators() {
    run_test(async {
        let app = shared_app().await;
        let (person, _) = common::user_holding(app, "prop_profile", &["access content"]).await;
        let (_, reviewer) = common::user_holding(
            app,
            "prop_reviewer",
            &[
                "access content",
                "access administration pages",
                "apply proposals",
            ],
        )
        .await;
        let a = actors(app).await;
        cleanup_for(app, person);
        let mut conn = app.db.acquire().await.unwrap();
        trovato_kernel::content::profile_kind::create_in(&mut conn, &[person])
            .await
            .unwrap();
        drop(conn);
        let profile: Uuid =
            sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
                .bind(person)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let secret = format!("words{}", Uuid::now_v7().simple());
        // The id as a caller may write it.
        for id in [profile.to_string(), profile.to_string().to_uppercase()] {
            let asked = json!({"id": id, "language": "it", "title": secret, "fields": {}});
            mcp_proposal(app, person, "item_translation_save", asked).await;
        }
        // One cannot be made, so asking for one is no proposal.
        let asked = json!({"content_type": "profile", "title": secret, "fields": {}});
        let principal = token_principal(app, a.admin).await;
        invoke(
            &app.state,
            &principal,
            Channel::Mcp,
            "item_create",
            asked,
            Mode::Execute,
        )
        .await
        .expect_err("a profile is made with its account");
        // Another person's that both may see, and one of an administrator.
        let post = make_item(app, a.admin, "Reviewed").await;
        mcp_proposal(app, a.admin, "item_publish", json!({"id": post})).await;
        // A translation of anything but a profile has a title, or asking is no proposal.
        let untitled = json!({"id": post, "language": "it", "fields": {}});
        let admin = token_principal(app, a.admin).await;
        let refused = invoke(
            &app.state,
            &admin,
            Channel::Mcp,
            "item_translation_save",
            untitled,
            Mode::Execute,
        )
        .await
        .expect_err("a translation without a title");
        assert!(format!("{refused:?}").contains("/title"), "{refused:?}");
        let asked = json!({"id": profile, "language": "it", "title": secret, "fields": {}});
        let theirs = mcp_proposal(app, a.admin, "item_translation_save", asked).await;
        let made: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM tool_proposal WHERE user_id = $1 ORDER BY id")
                .bind(person)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(made.len(), 2);
        let requester: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
            .bind(person)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let list = format!("/admin/proposals?requester={requester}");
        for (cookies, sees) in [(&reviewer, false), (&a.admin_cookies, true)] {
            let page = body_text(app.request_with_cookies(page_of(&list), cookies).await).await;
            assert_eq!(page.contains(&secret), sees, "the list: {sees}");
            for id in &made {
                let request = page_of(&format!("/admin/proposals/{id}"));
                let one = app.request_with_cookies(request, cookies).await;
                assert_eq!(one.status() == StatusCode::OK, sees, "{id}");
                assert_eq!(body_text(one).await.contains(&secret), sees, "{id}");
            }
        }

        let viewer = |id, rights: &[&str]| {
            let rights = rights.iter().map(|r| r.to_string()).collect();
            trovato_kernel::tap::UserContext::authenticated(id, rights)
        };
        let filter = proposals::Filter {
            requester: Some(requester),
            ..Default::default()
        };
        let reviews = viewer(Uuid::now_v7(), &["apply proposals"]);
        let administers = viewer(Uuid::now_v7(), &["apply proposals", "administer users"]);
        let own = viewer(person, &[]);
        for (who, counted) in [(&reviews, 0), (&administers, 2), (&own, 2)] {
            let (rows, total) = proposals::list(&app.db, who, &filter, 10, 0).await.unwrap();
            assert_eq!((rows.len(), total), (counted, counted as i64));
        }
        let names = proposals::tool_names(&app.db, &own).await.unwrap();
        assert_eq!(names, ["item_translation_save"]);

        // The person applies their own. With the profile, what others asked of it goes.
        proposals::apply(&app.state, person, made[0], false)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(profile)
            .execute(&app.db)
            .await
            .unwrap();
        let theirs: Uuid = theirs.parse().unwrap();
        assert!(proposals::find(&app.db, theirs).await.unwrap().is_none());
        let kept: Vec<String> =
            sqlx::query_scalar("SELECT input::text FROM tool_invocation WHERE user_id = ANY($1)")
                .bind([person, a.admin])
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert!(kept.len() >= 4, "{kept:?}");
        assert!(kept.iter().all(|row| !row.contains(&secret)), "{kept:?}");
    });
}

/// Two people who each asked for a change of the other's profile, and decided the
/// other's proposals, leave at once: each deletion takes the proposals in one order,
/// so neither waits for the other for ever.
#[test]
fn accounts_with_proposals_about_each_other_are_deleted_at_once() {
    run_test(async {
        let app = shared_app().await;
        for round in 0..12 {
            let mut people = Vec::new();
            for _ in 0..2 {
                let (person, _) = common::user_holding(app, "prop_leaves", &[]).await;
                cleanup_for(app, person);
                // One made by the build before profiles has none.
                if round % 2 == 0 {
                    let mut conn = app.db.acquire().await.unwrap();
                    trovato_kernel::content::profile_kind::create_in(&mut conn, &[person])
                        .await
                        .unwrap();
                }
                people.push(person);
            }
            for n in 0..40 {
                let (by, of) = (people[n % 2], people[(n / 2 + 1) % 2]);
                sqlx::query(
                    "INSERT INTO tool_proposal (id, tool, input, user_id, credential_kind, \
                         channel, summary, effect, created, expires, decided_by) \
                     SELECT gen_random_uuid(), 'item_update', jsonb_build_object('id', \
                         (SELECT id FROM item WHERE author_id = $2 AND kind = 4)), $1, \
                         'session', 'api', 'x', 'write', 1, 9999999999, $2",
                )
                .bind(by)
                .bind(of)
                .execute(&app.db)
                .await
                .unwrap();
            }
            let leave = |id: Uuid| async move {
                let mut tx = app.db.begin().await.unwrap();
                trovato_kernel::models::User::delete_in(&mut tx, id).await?;
                tx.commit().await?;
                anyhow::Ok(())
            };
            let (one, two) = tokio::join!(leave(people[0]), leave(people[1]));
            one.expect("the first leaves");
            two.expect("the second leaves");
        }
    });
}
