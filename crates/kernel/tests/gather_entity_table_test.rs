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
    DisplayFormat, GatherAccess, GatherDenied, GatherQuery, QueryContext, QueryDefinition,
    QueryDisplay,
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
        page_at: None,
        page_size_cap: None,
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
                fields: Some(serde_json::json!({ "field_start_date": "2026-05-01", "field_end_date": "2026-05-02" })),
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
         VALUES ($1, $2, $3, $4, 'plain_text', 0, $5, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(item)
    .bind(author)
    .bind(body)
    // Now, so it sorts first in a listing ordered newest first however many
    // comments other tests have left in the shared database.
    .bind(chrono::Utc::now().timestamp())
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

/// The same page refuses a signed-in visitor without the permission. The
/// seed declares none, so before B331 the page asked only for the record
/// baseline, `access content`; this is the page's gate, and
/// `a_declared_permission_does_not_replace_the_tables_own` is the run-time one.
#[test]
fn comment_admin_list_is_refused_without_administer_comments() {
    run_test(async {
        let app = shared_app().await;
        ensure_plugin_tables(app, "trovato_comments");
        app.state.gather().reload_from_db().await.expect("reload");
        let (_, cookies) = user_holding(app, "b331reader", &["access content"]).await;

        let (status, html) = get(app, "/gather/comment_admin_list", &cookies).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{html}");
    });
}

/// A stored gather over `comment` that declares a weaker permission is
/// refused at its page and its JSON endpoint, with 403, to a viewer holding
/// only the declared one: the gate in front of the query asks for the table's
/// permission too, so the run never starts and fails.
#[test]
fn a_declared_weaker_permission_is_refused_at_the_page_and_the_api() {
    run_test(async {
        let app = shared_app().await;
        let query_id = format!("b331_weaker_{}", Uuid::now_v7().simple());
        let query: GatherQuery = serde_json::from_value(serde_json::json!({
            "query_id": query_id,
            "label": "Comments, declared weaker",
            "description": null,
            "definition": {
                "base_table": "comment",
                "access": {"permission": "access content"}
            },
            "display": {"format": "table", "items_per_page": 10},
            "plugin": "core"
        }))
        .expect("definition parses");
        app.state
            .gather()
            .register_query(query)
            .await
            .expect("register");
        let (_, cookies) = user_holding(app, "b331weaker", &["access content"]).await;

        for uri in [
            format!("/gather/{query_id}"),
            format!("/api/v1/query/{query_id}/execute"),
        ] {
            let (status, body) = get(app, &uri, &cookies).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        }

        sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
            .bind(&query_id)
            .execute(&app.db)
            .await
            .expect("clean up");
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
/// administrator. The seeds leave `stage_aware` unset, so it is true, on
/// tables with no `stage_id`; the kernel reads such a table whole, so they
/// need no correction. Each count covers at least its page.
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
            assert!(definition.stage_aware, "{query_id} is seeded stage aware");
            // The count and the page are two statements, and other tests in
            // the binary write these tables (the audit log above all), so a
            // row can land between them. An undercount the gather makes
            // happens on every run; one a concurrent write makes does not
            // repeat, so three tries tell them apart.
            let mut tries = 0;
            loop {
                tries += 1;
                let result = run_as(app, &definition, Some(admin()))
                    .await
                    .unwrap_or_else(|e| panic!("{query_id} runs: {e:#}"));
                if result.total >= result.items.len() as u64 {
                    break;
                }
                assert!(
                    tries < 3,
                    "{query_id}: counted {} for a page of {}, {tries} times",
                    result.total,
                    result.items.len()
                );
            }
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

/// A definition over a table with no stages need not say so: one that leaves
/// `stage_aware` at its default reads the table whole, rather than failing in
/// Postgres on a missing `stage_id` column.
#[test]
fn a_stage_aware_definition_over_an_unstaged_table_reads_it_whole() {
    run_test(async {
        let app = shared_app().await;
        let definition: QueryDefinition = serde_json::from_value(serde_json::json!({
            "base_table": "category",
            "sorts": [{"field": "weight", "direction": "asc"}]
        }))
        .expect("definition parses");
        assert!(definition.stage_aware);
        run_as(app, &definition, Some(admin()))
            .await
            .expect("reads category");
    });
}

/// An entity table's rows skip the item access pass, so it may not join the
/// content that pass protects: a comment moderator would otherwise read the
/// title and fields of every item, unpublished or not.
#[test]
fn an_entity_table_may_not_join_item() {
    run_test(async {
        let app = shared_app().await;
        for target in ["item", "item_translation"] {
            let definition: QueryDefinition = serde_json::from_value(serde_json::json!({
                "base_table": "comment",
                "relationships": [{
                    "name": "parent",
                    "target_table": target,
                    "join_type": "inner",
                    "local_field": "item_id",
                    "foreign_field": "id"
                }],
                "fields": [{"field_name": "title", "table_alias": "parent"}]
            }))
            .expect("definition parses");
            let error = run_as(app, &definition, Some(admin()))
                .await
                .expect_err("refused");
            assert!(
                format!("{error:#}").contains(&format!("may not join '{target}'")),
                "got: {error:#}"
            );
        }
    });
}

/// A denied table and a table on neither list are refused, each for its own
/// reason, and not by Postgres.
#[test]
fn other_tables_are_still_refused() {
    run_test(async {
        let app = shared_app().await;
        for (table, reason) in [
            ("users", "may not be read by a gather"),
            ("item_type", "is not a content table"),
            ("gather_query", "is not a content table"),
        ] {
            let definition = QueryDefinition {
                base_table: table.to_string(),
                stage_aware: false,
                ..Default::default()
            };
            let error = run_as(app, &definition, Some(admin()))
                .await
                .expect_err(table);
            assert!(format!("{error:#}").contains(reason), "{table}: {error:#}");
        }
    });
}
