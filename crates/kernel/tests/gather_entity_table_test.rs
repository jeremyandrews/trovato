#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B331: the admin listings over kernel and plugin entity tables.
//!
//! `/gather/core.url_aliases`, `/gather/comment_admin_list` and the other
//! shipped admin gathers read `url_alias`, `comment`, `category`, `redirect`
//! and `audit_log`. The base table check accepted only `item` or a record
//! type, so every one of them answered 500. Each table now reads for a viewer
//! holding the permission its own admin screen takes, and for no one else.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use std::collections::HashMap;

use axum::body::Body;
use axum::body::to_bytes;
use axum::http::{Request, StatusCode};
use common::{TestApp, ensure_plugin_tables, run_test, shared_app, user_holding};
use trovato_kernel::gather::{
    DisplayFormat, GatherAccess, GatherDenied, QueryContext, QueryDefinition, QueryDisplay,
};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn holding(permissions: &[&str]) -> UserContext {
    UserContext::authenticated(
        Uuid::now_v7(),
        permissions.iter().map(|p| (*p).to_string()).collect(),
    )
}

fn display() -> QueryDisplay {
    QueryDisplay {
        format: DisplayFormat::Table,
        items_per_page: Some(50),
        ..Default::default()
    }
}

async fn run_as(
    app: &TestApp,
    definition: &QueryDefinition,
    viewer: Option<UserContext>,
) -> anyhow::Result<trovato_kernel::gather::GatherResult> {
    let ctx = QueryContext {
        current_user_id: None,
        viewer,
        url_args: HashMap::new(),
        current_item_id: None,
        current_item_fields: None,
        language: None,
    };
    app.state
        .gather()
        .execute_definition(
            definition,
            &display(),
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &ctx,
        )
        .await
}

/// A pending (unpublished) comment whose body is `body`, on a fresh item.
async fn pending_comment(app: &TestApp, author: Uuid, body: &str) {
    app.ensure_conference_type().await;
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: format!("entity table test {body}"),
                author_id: author,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    sqlx::query(
        "INSERT INTO comment (id, item_id, author_id, body, body_format, status, created, changed) \
         VALUES ($1, $2, $3, $4, 'plain_text', 0, 1, 1)",
    )
    .bind(Uuid::now_v7())
    .bind(item)
    .bind(author)
    .bind(body)
    .execute(&app.db)
    .await
    .expect("insert comment");
}

async fn get(app: &TestApp, uri: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    (
        status,
        String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
    )
}

/// The comment moderation listing the comments plugin ships, at its own page,
/// for the people who moderate comments. It answered 500 on `main`.
#[test]
fn comment_admin_list_shows_the_moderation_queue_to_a_comment_administrator() {
    run_test(async {
        let app = shared_app().await;
        ensure_plugin_tables(app, "trovato_comments");
        app.state.gather().reload_from_db().await.expect("reload");
        let (moderator, cookies) = user_holding(app, "b331mod", &["administer comments"]).await;
        let body = format!("pending-{}", Uuid::now_v7().simple());
        pending_comment(app, moderator, &body).await;

        let (status, html) = get(app, "/gather/comment_admin_list", &cookies).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(&body),
            "the pending comment is listed: {html}"
        );
    });
}

/// The same page refuses a signed-in visitor without the permission, and the
/// moderation queue is not shown to them.
#[test]
fn comment_admin_list_is_refused_without_administer_comments() {
    run_test(async {
        let app = shared_app().await;
        ensure_plugin_tables(app, "trovato_comments");
        app.state.gather().reload_from_db().await.expect("reload");
        let (reader, cookies) = user_holding(app, "b331reader", &["access content"]).await;
        let body = format!("hidden-{}", Uuid::now_v7().simple());
        pending_comment(app, reader, &body).await;

        let (status, html) = get(app, "/gather/comment_admin_list", &cookies).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{html}");
        assert!(!html.contains(&body), "{html}");
    });
}

/// `core.url_aliases`, the kernel's own alias listing, answers for an
/// administrator. It answered 500 on `main`.
#[test]
fn core_url_aliases_answers_for_an_administrator() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b331alias");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let alias = format!("/b331-{}", Uuid::now_v7().simple());
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created) \
             VALUES ($1, '/item/00000000-0000-0000-0000-000000000000', $2, 'en', $3, 1)",
        )
        .bind(Uuid::now_v7())
        .bind(&alias)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("insert alias");

        let (status, html) = get(
            app,
            &format!("/gather/core.url_aliases?alias={}", &alias[1..]),
            &cookies,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains(&alias), "the alias is listed: {html}");
    });
}

/// Every plugin-seeded admin listing runs, as its migrations leave it, for an
/// administrator: the stage flag its seed left unset is corrected.
#[test]
fn every_seeded_admin_listing_runs_for_an_administrator() {
    run_test(async {
        let app = shared_app().await;
        for (plugin, query_id) in [
            ("trovato_comments", "comment_admin_list"),
            ("trovato_categories", "category_admin_list"),
            ("trovato_redirects", "redirect_admin_list"),
            ("trovato_audit_log", "audit_log_admin"),
        ] {
            ensure_plugin_tables(app, plugin);
            let definition: serde_json::Value =
                sqlx::query_scalar("SELECT definition FROM gather_query WHERE query_id = $1")
                    .bind(query_id)
                    .fetch_one(&app.db)
                    .await
                    .expect("the seeded gather exists");
            let definition: QueryDefinition =
                serde_json::from_value(definition).expect("definition parses");
            run_as(app, &definition, Some(admin()))
                .await
                .unwrap_or_else(|e| panic!("{query_id} runs: {e:#}"));
        }
        for query_id in ["core.comment_list", "core.url_aliases"] {
            let query = app.state.gather().get_query(query_id).expect("registered");
            run_as(app, &query.definition, Some(admin()))
                .await
                .unwrap_or_else(|e| panic!("{query_id} runs: {e:#}"));
        }
    });
}

/// The permission is enforced when the gather runs, not only at its page, so
/// a definition declaring a weaker one (or an include, or a tile, none of
/// which pass the page's gate) cannot read the table without it.
#[test]
fn a_declared_permission_does_not_replace_the_tables_own() {
    run_test(async {
        let app = shared_app().await;
        let definition = QueryDefinition {
            base_table: "comment".to_string(),
            stage_aware: false,
            access: Some(GatherAccess {
                permission: Some("access content".to_string()),
            }),
            ..Default::default()
        };
        for viewer in [None, Some(holding(&["access content"]))] {
            let error = run_as(app, &definition, viewer)
                .await
                .expect_err("refused without administer comments");
            let denied = error
                .downcast_ref::<GatherDenied>()
                .unwrap_or_else(|| panic!("a GatherDenied, not a 500: {error:#}"));
            assert_eq!(denied.permission(), "administer comments");
        }
        run_as(app, &definition, Some(holding(&["administer comments"])))
            .await
            .expect("runs with administer comments");
    });
}

/// A stage-aware definition over a table with no stages is refused by name,
/// rather than sent to Postgres to fail on a missing `stage_id` column.
#[test]
fn a_stage_aware_definition_over_an_unstaged_table_is_refused_by_name() {
    run_test(async {
        let app = shared_app().await;
        let definition = QueryDefinition {
            base_table: "category".to_string(),
            stage_aware: true,
            ..Default::default()
        };
        let error = run_as(app, &definition, Some(admin()))
            .await
            .expect_err("refused");
        assert!(
            format!("{error:#}").contains("\"stage_aware\": false"),
            "got: {error:#}"
        );
    });
}

/// The denylist still wins, and a table on neither list is still refused.
#[test]
fn other_tables_are_still_refused() {
    run_test(async {
        let app = shared_app().await;
        for table in ["users", "item_type", "gather_query"] {
            let definition = QueryDefinition {
                base_table: table.to_string(),
                stage_aware: false,
                ..Default::default()
            };
            run_as(app, &definition, Some(admin()))
                .await
                .expect_err(table);
        }
    });
}
