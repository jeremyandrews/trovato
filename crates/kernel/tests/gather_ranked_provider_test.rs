#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A Gather filter declared by a named ranked candidate provider: a provider
//! that is not registered fails loudly, never as an unfiltered list.
//!
//! The import and editor halves refuse the definition and name the plugin to
//! enable. At run time an administrator gets an error, and anyone else gets no
//! rows. The semantic filter is the kernel's first provider, `trovato_semantic`,
//! so it keeps working as before.

mod common;

use axum::body::Body;
use axum::http::Request;
use common::{TestApp, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::import_config;
use trovato_kernel::gather::{QueryContext, QueryDefinition, QueryDisplay};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// A definition whose only filter names a provider nobody registered.
fn unknown_provider_definition() -> Value {
    json!({
        "base_table": "item",
        "item_type": "conference",
        "stage_aware": true,
        "filters": [
            {"field": "id", "operator": {"ranked": "trovato_no_such_provider"}, "value": "rust"}
        ]
    })
}

fn admin_ctx() -> QueryContext {
    QueryContext {
        viewer: Some(UserContext::administrator(
            Uuid::nil(),
            vec!["administer site".to_string()],
        )),
        ..QueryContext::default()
    }
}

async fn run(
    app: &TestApp,
    definition: &QueryDefinition,
    ctx: &QueryContext,
) -> anyhow::Result<u64> {
    let display = QueryDisplay {
        items_per_page: Some(25),
        ..Default::default()
    };
    app.state
        .gather()
        .execute_definition(definition, &display, 1, HashMap::new(), LIVE_STAGE_ID, ctx)
        .await
        .map(|r| r.total)
}

/// An import of a config set whose Gather names an unknown provider is refused,
/// and the message names the plugin to enable.
#[tokio::test]
async fn import_refuses_an_unknown_ranked_provider() {
    let db = trovato_test_utils::ScratchDb::create("rankedimport").await;
    trovato_kernel::db::run_migrations(db.pool()).await.unwrap();
    let dir: PathBuf = std::env::temp_dir().join(format!("trovato_ranked_{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let query = json!({
        "query_id": "ranked_unknown",
        "label": "Ranked unknown",
        "definition": unknown_provider_definition(),
        "display": {},
        "plugin": "core"
    });
    std::fs::write(
        dir.join("gather_query.ranked_unknown.yml"),
        serde_json::to_string(&query).unwrap(),
    )
    .unwrap();

    let storage = DirectConfigStorage::new(db.pool().clone());
    let err = import_config(&storage, db.pool(), &dir, false)
        .await
        .expect_err("an unknown provider must fail the import");
    let text = format!("{err:#?}");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        text.contains("trovato_no_such_provider") && text.contains("enable"),
        "the message names the plugin to enable: {text}"
    );
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM gather_query WHERE query_id = $1")
        .bind("ranked_unknown")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(stored, 0, "nothing is written");
}

/// The Gather editor refuses to save a definition naming an unknown provider.
#[test]
fn editor_refuses_an_unknown_ranked_provider() {
    run_test(async {
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin(
                "ranked_editor",
                "test-password-123",
                "ranked_editor@example.com",
            )
            .await;
        let id = "ranked.editor_unknown";
        let bucket = "ranked-editor";
        let new_page = app
            .request_with_cookies(
                Request::get("/admin/gather/create")
                    .header("x-forwarded-for", test_ip_for(bucket))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let html = String::from_utf8_lossy(
            &axum::body::to_bytes(new_page.into_body(), 4 << 20)
                .await
                .unwrap(),
        )
        .to_string();
        let body = format!(
            "{}&query_id={id}&label=Ranked&description=&definition_json={}&display_json={}",
            common::form_fields(&html, "gather-form"),
            urlencoding::encode(&unknown_provider_definition().to_string()),
            urlencoding::encode("{}"),
        );
        let response = app
            .request_with_cookies(
                Request::post("/admin/gather/create")
                    .header(
                        axum::http::header::CONTENT_TYPE,
                        "application/x-www-form-urlencoded",
                    )
                    .header("x-forwarded-for", test_ip_for(bucket))
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let text = String::from_utf8_lossy(
            &axum::body::to_bytes(response.into_body(), 4 << 20)
                .await
                .unwrap(),
        )
        .to_string();
        let stored = app.state.gather().get_query(id);
        app.state.gather().delete_query(id).await.ok();
        assert_ne!(
            status,
            axum::http::StatusCode::SEE_OTHER,
            "save refused: {text}"
        );
        assert!(
            text.contains("trovato_no_such_provider") && text.contains("enable the plugin"),
            "names the plugin to enable: {text}"
        );
        assert!(stored.is_none(), "nothing stored");
    });
}

/// At run time an administrator sees an error; anyone else gets no rows, and
/// neither gets the unfiltered list.
#[test]
fn run_time_errors_for_admin_and_is_empty_for_others() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_items().await;
        let definition: QueryDefinition =
            serde_json::from_value(unknown_provider_definition()).expect("the definition parses");

        let err = run(app, &definition, &admin_ctx())
            .await
            .expect_err("an administrator sees an error");
        assert!(
            format!("{err:#}").contains("trovato_no_such_provider"),
            "{err:#}"
        );

        let anonymous = run(app, &definition, &QueryContext::default())
            .await
            .expect("an anonymous visitor gets an empty list, not an error");
        assert_eq!(anonymous, 0, "never the unfiltered list");
    });
}

/// The semantic filter is served by the kernel's `trovato_semantic` provider:
/// the operator spelling is unchanged and the definition stays valid.
#[test]
fn semantic_similarity_is_the_trovato_semantic_provider() {
    run_test(async {
        let definition: QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "filters": [{"field": "id", "operator": "semantic_similarity", "value": "rust"}]
        }))
        .unwrap();
        assert!(
            trovato_kernel::gather::GatherService::ranked_provider_errors(&definition).is_empty()
        );
        let named: QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "filters": [{"field": "id", "operator": {"ranked": "trovato_semantic"}, "value": "rust"}]
        }))
        .unwrap();
        assert!(trovato_kernel::gather::GatherService::ranked_provider_errors(&named).is_empty());
    });
}

/// An exposed filter on an unregistered provider that the reader left
/// unanswered is not dropped as match-all: it still fails for an
/// administrator and lists nothing for anyone else.
#[test]
fn an_unanswered_exposed_filter_on_an_unknown_provider_still_fails() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_items().await;
        let definition: QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "item_type": "conference",
            "stage_aware": true,
            "filters": [{
                "field": "id",
                "operator": {"ranked": "trovato_no_such_provider"},
                "value": null,
                "exposed": true
            }]
        }))
        .expect("the definition parses");

        assert!(run(app, &definition, &admin_ctx()).await.is_err());
        let anonymous = run(app, &definition, &QueryContext::default())
            .await
            .expect("no error for a visitor");
        assert_eq!(anonymous, 0, "never the unfiltered list");
    });
}

/// A set mixing a valid entity with a Gather naming an unknown provider is
/// refused whole: a dry run names the plugin to enable, and a real import
/// writes neither file.
#[tokio::test]
async fn a_mixed_set_with_an_unknown_provider_writes_nothing() {
    let db = trovato_test_utils::ScratchDb::create("rankedmixed").await;
    trovato_kernel::db::run_migrations(db.pool()).await.unwrap();
    let dir: PathBuf = std::env::temp_dir().join(format!("trovato_mixed_{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("category.ranked_mixed_topics.yml"),
        "id: ranked_mixed_topics\nlabel: Topics\ndescription: null\nhierarchy: 0\nweight: 0\n",
    )
    .unwrap();
    let query = json!({
        "query_id": "ranked_mixed",
        "label": "Ranked mixed",
        "definition": unknown_provider_definition(),
        "display": {},
        "plugin": "core"
    });
    std::fs::write(
        dir.join("gather_query.ranked_mixed.yml"),
        serde_json::to_string(&query).unwrap(),
    )
    .unwrap();

    let storage = DirectConfigStorage::new(db.pool().clone());
    for dry_run in [true, false] {
        let err = import_config(&storage, db.pool(), &dir, dry_run)
            .await
            .expect_err("an unknown provider must fail the set");
        let text = format!("{err:#?}");
        assert!(
            text.contains("trovato_no_such_provider") && text.contains("enable"),
            "dry_run={dry_run}: names the plugin to enable: {text}"
        );
    }
    let categories: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM category WHERE id = 'ranked_mixed_topics'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(categories, 0, "the valid entity is not written either");
}

/// The provider error comes before the current item check: an administrator
/// sees it even where a second filter names an item the standalone gather does
/// not have, and a visitor gets no rows and no total.
#[test]
fn an_unknown_provider_is_reported_before_the_current_item_check() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_items().await;
        let definition: QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "item_type": "conference",
            "stage_aware": true,
            "filters": [
                {"field": "id", "operator": {"ranked": "trovato_no_such_provider"}, "value": "rust"},
                {"field": "fields.tags", "operator": "equals", "value": "current_item.fields.tags"}
            ]
        }))
        .expect("the definition parses");

        let err = run(app, &definition, &admin_ctx())
            .await
            .expect_err("an administrator sees the provider error");
        assert!(
            format!("{err:#}").contains("trovato_no_such_provider"),
            "{err:#}"
        );
        let anonymous = run(app, &definition, &QueryContext::default())
            .await
            .expect("no error for a visitor");
        assert_eq!(anonymous, 0);
    });
}
